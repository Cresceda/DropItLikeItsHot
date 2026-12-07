//! The settings menu over the game: toggled with F10, driven by a pad's
//! d-pad or left stick, A, B, Y and the shoulders, or by the keyboard's
//! arrows, Enter, Escape, Delete, Tab and the page keys
//! (`crate::modules::gameinput` gives the buttons held at each of its
//! polls). While it is open, and until everything is let go after it
//! closes, the title is given no pad or keyboard input. Drawn by
//! `larp_gpu::overlay` (its `menu`): pages by topic in a rail, the page's
//! rows, the selected row's description and the pad's prompts.
//!
//! Up and down move between rows; left and right (or A) start choosing the
//! row's value and step it, A sets it, B cancels; Y sets the default; the
//! shoulders change the page; B closes.

use std::time::{Duration, Instant};

use larp_game::settings::{Page, TOPICS, Target, Topic, When};
use larp_gpu::overlay::{self, Menu as View, MenuRow, Pad, Tag, VISIBLE_ROWS};

use super::{Pick, QUEUED, State, file, save, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;
/// Not the menu's: F7 (`LARP_FIRST_PERSON_KEY`) switches the `first_person` option, menu open or not.
pub const FIRST_PERSON: u32 = 0x200;
/// The selected option back to its default (Y, Delete, Backspace).
pub const DEFAULT: u32 = 0x400;

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);

/// The pages: one for each topic, then About.
const PAGES: usize = TOPICS.len() + 1;

#[derive(Default)]
pub(super) struct Menu {
    open: bool,
    page: usize,
    /// Per page: the row the cursor is on and the first one shown.
    cursor: [usize; PAGES],
    top: [usize; PAGES],
    /// While a value is being chosen: its index in the option's picks
    /// (0 the default).
    edit: Option<usize>,
    /// What was held at the last poll.
    held: u32,
    /// The direction repeating and when it repeats next.
    repeat: Option<(u32, Instant)>,
    /// Closed, and the title gets nothing until all is let go.
    swallow: bool,
    /// A line for the next panel (a refused change, the log folder opened), and whether it warns.
    note: Option<(String, bool)>,
    /// The prompts' pad, found as the menu opens.
    playstation: bool,
}

/// A row of a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    /// An option, by index into the state's.
    Opt(usize),
    OpenLog,
    Version,
}

/// The rows of page `page`: a topic's options (not one given at the launch
/// alone), in the table's order; About's two.
fn items(s: &State, page: usize) -> Vec<Item> {
    match TOPICS.get(page) {
        Some(&topic) => {
            (0..s.opts.len()).filter(|&i| s.opts[i].def.topic() == topic && !s.opts[i].def.at_launch()).map(Item::Opt).collect()
        }
        None => vec![Item::OpenLog, Item::Version],
    }
}

fn page_name(page: usize) -> &'static str {
    TOPICS.get(page).map_or("About", |t| t.name())
}

/// larp-dilih's version, as the launcher gives it (`LARP_VERSION`).
fn version() -> String {
    std::env::var("LARP_VERSION").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| "dev build".to_owned())
}

/// Where the open-the-log-folder row points: the launcher's log folder
/// (`LARP_LOG_DIR`), else the settings file's.
fn log_folder(s: &State) -> std::path::PathBuf {
    std::env::var_os("LARP_LOG_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| s.path.parent().map(std::path::Path::to_path_buf))
        .unwrap_or_default()
}

/// Where `pick` stands in an option's picks: the default first.
fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// Whether the prompts are PlayStation's: the `button_prompts` option (or
/// `LARP_PROMPTS`) as the run took it, else a PlayStation pad connected now.
fn playstation(s: &State) -> bool {
    let chosen = s.opts.iter().find(|o| o.def.target == Target::Pad(larp_game::settings::PadPart::Prompts)).and_then(|o| {
        o.env.as_ref().map(|e| e.0.to_ascii_lowercase()).or_else(|| o.running.map(|i| o.def.choices[i].text.to_owned()))
    });
    match chosen.as_deref() {
        Some("playstation" | "ps" | "dualsense") => true,
        Some("xbox" | "keys" | "keycaps" | "keyboard" | "kb") => false,
        _ => crate::modules::gameinput::playstation_pad_present(),
    }
}

/// The menu's share of a poll of the input: `held`, the actions held now,
/// and whether anything at all is pressed. True if the title is to get no
/// input from this poll.
pub fn input(held: u32, anything: bool) -> bool {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    let pressed = held & !s.menu.held;
    s.menu.held = held;
    if pressed & FIRST_PERSON != 0
        && let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson)
    {
        // Its choices are off, on.
        change(s, o, Some(usize::from(!crate::firstperson::on())));
        if s.menu.open {
            show(s);
        }
    }
    // LARP_OVERLAY=0: no menu is drawn, so none opens (an unseen one would take the input).
    if pressed & TOGGLE != 0 && overlay::enabled() {
        if s.menu.open {
            close(s);
        } else {
            s.menu.open = true;
            s.menu.swallow = false;
            s.menu.playstation = playstation(s);
            show(s);
        }
        return true;
    }
    if !s.menu.open {
        if s.menu.swallow && anything {
            return true;
        }
        s.menu.swallow = false;
        return false;
    }
    let now = Instant::now();
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if act != 0 {
        act_on(s, act);
        if s.menu.open {
            show(s);
        }
    }
    true
}

fn close(s: &mut State) {
    s.menu.open = false;
    s.menu.edit = None;
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.swallow = true;
    overlay::hide();
}

/// Whether option `o` is fixed by the environment (then not changed here).
fn fixed(s: &State, o: usize) -> Option<&'static str> {
    s.opts[o].def.env.filter(|_| s.opts[o].env.is_some())
}

fn act_on(s: &mut State, act: u32) {
    let page = s.menu.page;
    let list = items(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let Some(&item) = list.get(at) else { return };
    s.menu.note = None;
    if let (Some(e), Item::Opt(o)) = (s.menu.edit, item) {
        let n = s.opts[o].def.choices.len() + 1;
        if act & LEFT != 0 {
            s.menu.edit = Some((e + n - 1) % n);
            return;
        } else if act & RIGHT != 0 {
            s.menu.edit = Some((e + 1) % n);
            return;
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            change(s, o, pick(e));
            return;
        } else if act & BACK != 0 {
            s.menu.edit = None;
            return;
        }
        // Anything else lets the choice go and does what it does.
        s.menu.edit = None;
    }
    if act & UP != 0 {
        s.menu.cursor[page] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[page] = (at + 1) % list.len();
    } else if act & PREV_PAGE != 0 {
        s.menu.page = (page + PAGES - 1) % PAGES;
    } else if act & NEXT_PAGE != 0 {
        s.menu.page = (page + 1) % PAGES;
    } else if act & (LEFT | RIGHT | CONFIRM | DEFAULT) != 0 {
        match item {
            Item::Opt(o) => match fixed(s, o) {
                Some(var) => s.menu.note = Some((format!("Fixed by {var} in the environment: not changed here."), true)),
                None if act & DEFAULT != 0 => change(s, o, None),
                None => {
                    let n = s.opts[o].def.choices.len() + 1;
                    let e = index(s.opts[o].wanted);
                    s.menu.edit = Some(match act {
                        a if a & LEFT != 0 => (e + n - 1) % n,
                        a if a & RIGHT != 0 => (e + 1) % n,
                        _ => e,
                    });
                }
            },
            Item::OpenLog if act & CONFIRM != 0 => {
                let dir = log_folder(s);
                s.menu.note = Some(match std::process::Command::new("explorer.exe").arg(&dir).spawn() {
                    Ok(_) => (format!("Opened {} in Explorer.", dir.display()), false),
                    Err(e) => (format!("{} could not be opened ({e}).", dir.display()), true),
                });
            }
            Item::OpenLog | Item::Version => {}
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    // The cursor's row stays in view.
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    s.menu.top[page] = in_view(s.menu.top[page], at);
}

/// The first row shown so that row `at` is in view, from `top`.
fn in_view(top: usize, at: usize) -> usize {
    if at < top {
        at
    } else if at >= top + VISIBLE_ROWS {
        at + 1 - VISIBLE_ROWS
    } else {
        top
    }
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    opt.wanted = to;
    let text = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, text, def.page);
    let saved = match save(&s.path, &s.file.text()) {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    };
    let opt = &mut s.opts[o];
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            super::ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now { "at once" } else { "at once, by the title's frame reset" }.to_owned()
        }
        When::Start(why) | When::Restart(why) => format!("at the next start ({why})"),
    };
    println!("settings       menu: {} {} -> {}, {when}; {saved}", def.key, was, opt.text(to));
}

/// The menu as it stands, shown from the next present.
fn show(s: &State) {
    let page = s.menu.page;
    let list = items(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let ps = s.menu.playstation;
    let rows = list
        .iter()
        .enumerate()
        .map(|(i, &item)| match item {
            Item::Opt(o) => {
                let opt = &s.opts[o];
                let mut tags = Vec::new();
                if matches!(opt.when(s.live), When::Start(_) | When::Restart(_)) {
                    tags.push(Tag::Restart);
                }
                if opt.def.page == Page::Untested {
                    tags.push(Tag::Untested);
                }
                if opt.env.is_some() {
                    tags.push(Tag::Env);
                }
                let value = match (&opt.env, s.menu.edit.filter(|_| i == at)) {
                    (Some((text, _)), _) => text.clone(),
                    (None, Some(e)) => opt.text(pick(e)),
                    (None, None) => opt.text(opt.wanted),
                };
                MenuRow { label: opt.def.label.to_owned(), tags, value, arrows: opt.env.is_none() }
            }
            Item::OpenLog => MenuRow {
                label: "Open the log folder".into(),
                tags: Vec::new(),
                value: if ps { "press \u{2715}" } else { "press A" }.into(),
                arrows: false,
            },
            Item::Version => MenuRow { label: "Version".into(), tags: Vec::new(), value: version(), arrows: false },
        })
        .collect();
    let (about_title, about, mut status, mut warn) = match list.get(at) {
        Some(&Item::Opt(o)) => {
            let opt = &s.opts[o];
            let (status, warn) = match (&opt.env, opt.def.env) {
                (Some((text, _)), Some(var)) => (format!("Fixed by {var}={text} in the environment; the file's value is not used."), false),
                _ if s.manager.is_none() && opt.def.target.in_block() => {
                    ("No hooks for this build: the title's settings are not changed.".to_owned(), true)
                }
                _ => {
                    let when = opt.when(s.live);
                    let running = if opt.wanted != opt.running && !matches!(when, When::Now | When::Reset) {
                        format!("This run: {}.", opt.text(opt.running))
                    } else {
                        super::ours_status(opt.def.target)
                    };
                    (format!("{} {running}", file::when(when)).trim_end().to_owned(), false)
                }
            };
            let about = match s.menu.edit {
                Some(_) => format!("{} Now: {}.", opt.def.about, opt.text(opt.wanted)),
                None => opt.def.about.to_owned(),
            };
            (opt.def.label.to_owned(), about, status, warn)
        }
        Some(Item::OpenLog) => (
            "Open the log folder".to_owned(),
            format!("Opens {} in Explorer: one log a run, for bug reports.", log_folder(s).display()),
            String::new(),
            false,
        ),
        Some(Item::Version) => (
            "Version".to_owned(),
            "larp-dilih: CNF's larp, DropItLikeItsHot's work and the community's fixes. GPL-3.0-or-later.".to_owned(),
            String::new(),
            false,
        ),
        None => (String::new(), String::new(), String::new(), false),
    };
    if let Some((note, w)) = &s.menu.note {
        (status, warn) = (note.clone(), *w);
    }
    let topic = TOPICS.get(page).copied();
    overlay::show_menu(View {
        version: version(),
        pages: (0..PAGES).map(|p| page_name(p).to_owned()).collect(),
        page,
        title: page_name(page).to_owned(),
        hint: topic.map_or_else(|| format!("larp-dilih {}", version()), |t: Topic| t.hint().to_owned()),
        rows,
        selected: at,
        top: s.menu.top[page].min(at),
        editing: s.menu.edit.is_some(),
        about_title,
        about,
        status,
        warn,
        pad: if ps { Pad::PlayStation } else { Pad::Xbox },
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_stays_in_view() {
        assert_eq!(in_view(0, 0), 0);
        assert_eq!(in_view(0, VISIBLE_ROWS - 1), 0);
        assert_eq!(in_view(0, VISIBLE_ROWS), 1);
        assert_eq!(in_view(5, 2), 2);
        assert_eq!(in_view(3, 20), 21 - VISIBLE_ROWS);
    }

    #[test]
    fn every_option_of_the_file_is_on_exactly_one_page() {
        use larp_game::settings::SETTINGS;
        let menu: Vec<&str> = SETTINGS.iter().filter(|s| !s.at_launch()).map(|s| s.key).collect();
        let mut on_pages = Vec::new();
        for t in TOPICS {
            on_pages.extend(SETTINGS.iter().filter(|s| !s.at_launch() && s.topic() == t).map(|s| s.key));
        }
        on_pages.sort_unstable();
        let mut want = menu.clone();
        want.sort_unstable();
        assert_eq!(on_pages, want);
        assert_eq!(PAGES, 8);
        assert_eq!(page_name(PAGES - 1), "About");
    }
}
