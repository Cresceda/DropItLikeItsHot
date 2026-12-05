//! The menu as lines of coloured text ([`super::font::Line`]): always
//! [`LINES`] lines, so its picture keeps one size.

use super::font::{ACCENT, BAR, DIM, Line, PROBLEM, WHITE, fit, wrap};
use super::model::{Id, Menu, PAGES, Row, SETTINGS, TOOLS, When, rows};

/// The menu's characters a line, and its lines.
pub(crate) const COLUMNS: usize = 62;
pub(crate) const LINES: usize = 30;

/// Columns of a setting's line: its name, its choice, when it applies.
const VALUE_AT: usize = 22;
const TAG_AT: usize = 46;
/// Between what a setting runs with now and what the next start uses, where they differ.
const THEN: &str = " > NEXT: ";
/// Lines of the page's own part (between the tabs and the help).
const BODY: usize = 20;
/// Lines of what the line picked does.
const HELP: usize = 5;
/// The STATUS page's values' column.
const INFO_AT: usize = 16;

/// What the menu shows besides its settings.
#[derive(Clone, Debug, Default)]
pub(crate) struct Extra {
    /// The STATUS page: (name, value) lines; one without a value is a heading, and the one
    /// named PROBLEM says what is wrong.
    pub(crate) info: Vec<(String, String)>,
    /// The last thing done (saved, a tool's result).
    pub(crate) status: String,
    /// Per setting: what this run uses, in words, when it is not one of the
    /// choices or differs from the one saved.
    pub(crate) running: Vec<Option<String>>,
}

/// What setting `i` runs with now, in a word, where that is not the choice its line shows (the
/// one saved for the next start, or picked): a start by the script, or by the test harness,
/// reads no `launcher.ini`, and a change waits for the next start. `None` where the line's choice
/// is what runs (always so for a setting that changes at once), or what runs is not known.
fn in_effect(menu: &Menu, i: usize) -> Option<&'static str> {
    let s = &SETTINGS[i];
    if s.when == When::Live {
        return None;
    }
    match menu.running(i) {
        Some(c) if c != menu.shown(i) => Some(s.choices[c].label),
        // (No choice of ray tracing's: the title's own ray casting.)
        None if s.id == Id::RayTracing => Some("RAYCAST"),
        _ => None,
    }
}

/// The menu's lines.
pub(crate) fn menu_lines(menu: &Menu, extra: &Extra) -> Vec<Line> {
    let mut out = Vec::with_capacity(LINES);
    out.push(Line::text(" DILIH", ACCENT).at(COLUMNS - 12, "F1: CLOSE", DIM));
    // the tabs
    let mut tabs = Line::text(" ", WHITE);
    for page in PAGES {
        let name = page.name();
        tabs = if page == menu.page() {
            tabs.at(0, format!("[{name}]"), WHITE).at(0, " ", WHITE)
        } else {
            tabs.at(0, format!(" {name} "), DIM).at(0, " ", DIM)
        };
    }
    if menu.row() == Row::Tabs {
        tabs = tabs.with_bar(BAR);
    }
    out.push(tabs);
    out.push(Line::text(format!(" {}", "-".repeat(COLUMNS - 2)), DIM));
    let mut body: Vec<Line> = Vec::new();
    let picked = menu.row();
    for row in rows(menu.page()) {
        match row {
            Row::Tabs => {}
            Row::Setting(i) => {
                let s = &SETTINGS[i];
                let label = s.choices[menu.shown(i)].label;
                // (A choice picked and not applied yet: the heading colour and a star.)
                let colour = if menu.is_pending(i) { ACCENT } else { WHITE };
                let star = if menu.is_pending(i) { " *" } else { "" };
                let mut line = Line::text(format!(" {}", s.label), WHITE);
                line = match in_effect(menu, i) {
                    // What runs now first; what is saved for the next start after it, said as such.
                    Some(now) => {
                        let next = if row == picked { format!("< {label} >{star}") } else { format!("{label}{star}") };
                        let room = COLUMNS.saturating_sub(VALUE_AT + 2 + now.len() + THEN.len());
                        line.at(VALUE_AT, format!("  {now}"), WHITE).at(0, THEN, DIM).at(0, fit(&next, room), colour)
                    }
                    None => {
                        let value = if row == picked { format!("< {label} >{star}") } else { format!("  {label}{star}") };
                        line.at(VALUE_AT, fit(&value, TAG_AT - VALUE_AT - 1), colour).at(TAG_AT, s.when.tag(), DIM)
                    }
                };
                if row == picked {
                    line = line.with_bar(BAR);
                }
                body.push(line);
            }
            Row::Tool(tool) => {
                let name = TOOLS.iter().find(|(t, _, _)| *t == tool).map_or("", |(_, n, _)| *n);
                let mut line = Line::text(format!(" {}", if row == picked { format!("> {name}") } else { format!("  {name}") }), WHITE);
                if row == picked {
                    line = line.with_bar(BAR);
                }
                body.push(line);
            }
        }
    }
    if menu.page() == super::model::Page::Status {
        for (name, value) in &extra.info {
            if value.is_empty() {
                body.push(Line::text(format!(" {name}"), ACCENT));
                continue;
            }
            let (named, said) = if name == "PROBLEM" { (PROBLEM, PROBLEM) } else { (DIM, WHITE) };
            let mut first = true;
            for part in wrap(value, COLUMNS - INFO_AT - 1) {
                let head = if first { format!(" {name}") } else { String::new() };
                body.push(Line::text(head, named).at(INFO_AT, part, said));
                first = false;
            }
        }
    }
    body.truncate(BODY);
    body.resize(BODY, Line::blank());
    out.extend(body);
    // what the line picked does
    let help = match picked {
        Row::Tabs => "LEFT/RIGHT: ANOTHER PAGE. DOWN: ITS SETTINGS. F3 (MENU OPEN OR NOT): THE STATS ON SCREEN, COMPACT, FULL, HIDDEN. \
                      ORANGE ALWAYS MEANS A PROBLEM."
            .to_owned(),
        Row::Setting(i) => {
            let s = &SETTINGS[i];
            match extra.running.get(i).cloned().flatten() {
                Some(now) => format!("THIS RUN: {now}. {}", s.hint),
                None => s.hint.to_owned(),
            }
        }
        Row::Tool(tool) => TOOLS.iter().find(|(t, _, _)| *t == tool).map_or("", |(_, _, h)| *h).to_owned(),
    };
    let mut help: Vec<Line> = wrap(&help, COLUMNS - 2).into_iter().map(|l| Line::text(format!(" {l}"), DIM)).collect();
    help.truncate(HELP);
    help.resize(HELP, Line::blank());
    out.extend(help);
    let failed = extra.status.starts_with("NOT SAVED");
    out.push(Line::text(format!(" {}", fit(&extra.status, COLUMNS - 2)), if failed { PROBLEM } else { WHITE }));
    let pending = menu.pending_count();
    let keys = if pending > 0 {
        format!(" ENTER/A: APPLY {pending} CHANGE{}   ESC/B: DROP AND CLOSE", if pending == 1 { "" } else { "S" })
    } else {
        " ARROWS/D-PAD  LEFT/RIGHT CHANGE  ENTER/A APPLY  ESC/B CLOSE".to_owned()
    };
    out.push(Line::text(fit(&keys, COLUMNS), if pending > 0 { ACCENT } else { DIM }));
    debug_assert_eq!(out.len(), LINES);
    out
}

#[cfg(test)]
mod tests {
    use super::super::font::drawable;
    use super::super::keys::{DOWN, LEFT, NEXT, RIGHT, TOGGLE};
    use super::super::model::Page;
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|(t, _)| t.as_str()).collect()).collect()
    }

    fn check(lines: &[Line], columns: usize) {
        for line in text(lines) {
            assert!(line.chars().count() <= columns, "too long: {line:?}");
            assert!(line.chars().all(drawable), "a character without a picture: {line:?}");
        }
    }

    #[test]
    fn every_page_fits_and_draws() {
        let mut menu = Menu::new(vec![0; SETTINGS.len()], vec![None; SETTINGS.len()]);
        menu.press(TOGGLE);
        let extra = Extra {
            info: vec![
                ("THIS PC".into(), String::new()),
                ("GPU".into(), "NVIDIA GEFORCE RTX 4080 SUPER (DRIVER 32.0.15.6614)".into()),
                ("PROBLEM".into(), "RAM NEARLY FULL, 1.6 GB FREE".into()),
            ],
            status: "SAVED TO LAUNCHER.INI".into(),
            running: vec![Some("NATIVE DXR".into()); SETTINGS.len()],
        };
        for _ in PAGES {
            for _ in 0..8 {
                let lines = menu_lines(&menu, &extra);
                assert_eq!(lines.len(), LINES);
                check(&lines, COLUMNS);
                // exactly one line has the bar: the one picked
                assert_eq!(lines.iter().filter(|l| l.bar.is_some()).count(), 1, "{:?}", menu.page());
                menu.press(DOWN);
            }
            menu.press(NEXT);
        }
        // every choice of every setting, picked and pending
        for page in [Page::Picture, Page::Smoothness, Page::Controls] {
            while menu.page() != page {
                menu.press(NEXT);
            }
            for _ in 1..rows(page).len() {
                menu.press(DOWN);
                for _ in 0..8 {
                    menu.press(RIGHT);
                    check(&menu_lines(&menu, &extra), COLUMNS);
                }
                menu.press(LEFT);
            }
        }
    }

    #[test]
    fn the_status_page_wraps_long_values_and_colours_only_a_problem() {
        let mut menu = Menu::new(vec![0; SETTINGS.len()], vec![None; SETTINGS.len()]);
        menu.press(TOGGLE);
        assert_eq!(menu.page(), Page::Status, "the page the menu opens on");
        let long = "A ".repeat(40);
        let info = vec![("ON NOW".into(), String::new()), ("LONG".into(), long), ("PROBLEM".into(), "RAM NEARLY FULL".into())];
        let lines = menu_lines(&menu, &Extra { info, ..Extra::default() });
        let t = text(&lines);
        assert_eq!((t[3].as_str(), lines[3].spans[0].1), (" ON NOW", ACCENT), "a heading");
        assert!(t[4].starts_with(" LONG"));
        assert!(t[5].starts_with(&" ".repeat(INFO_AT)), "{:?}", t[5]);
        let wrong: Vec<&String> = lines.iter().zip(&t).filter(|(l, _)| l.spans.iter().any(|(_, c)| *c == PROBLEM)).map(|(_, t)| t).collect();
        assert_eq!(wrong.len(), 1, "{wrong:?}");
        assert!(wrong[0].starts_with(" PROBLEM"));
        // A change that could not be saved is one too; a saved one is not.
        let status = |text: &str| menu_lines(&menu, &Extra { status: text.into(), ..Extra::default() })[LINES - 2].spans[0].1;
        assert_eq!(status("NOT SAVED TO LAUNCHER.INI (ACCESS DENIED)."), PROBLEM);
        assert_eq!(status("SAVED. NOW: SHARPENING."), WHITE);
    }

    /// A line says what runs now first, and what is saved for the next start only where that
    /// differs (run AO268: started borderless by the script, the menu said WITH A CAPTION).
    #[test]
    fn a_line_shows_what_runs_now_and_then_what_the_next_start_uses() {
        use super::super::model::index;
        let (window, rt, sharpen) = (index(Id::Window), index(Id::RayTracing), index(Id::Sharpening));
        // saved: with a caption, ray tracing on, sharpening off; running: borderless, ray casting, CAS light
        let mut saved = vec![0; SETTINGS.len()];
        saved[rt] = 1;
        let mut running = vec![Some(0); SETTINGS.len()];
        running[window] = Some(1);
        running[rt] = None;
        running[sharpen] = Some(1);
        let mut menu = Menu::new(saved, running);
        menu.press(TOGGLE);
        menu.press(NEXT);
        let line = |menu: &Menu, label: &str| text(&menu_lines(menu, &Extra::default())).into_iter().find(|l| l.starts_with(label)).unwrap();
        assert_eq!(line(&menu, " WINDOW").trim_end(), " WINDOW                 BORDERLESS > NEXT: WINDOWED");
        assert_eq!(line(&menu, " RAY TRACING").trim_end(), " RAY TRACING            RAYCAST > NEXT: ON (DXR)");
        assert_eq!(line(&menu, " DLSS").trim_end(), " DLSS                   OFF                   RESTART", "saved is what runs: as before");
        assert_eq!(line(&menu, " SHARPENING").trim_end(), " SHARPENING             OFF                   NOW", "changes at once: one value");
        // Picked and changed to what runs: nothing left to say but the star.
        while menu.row() != Row::Setting(window) {
            menu.press(DOWN);
        }
        assert_eq!(line(&menu, " WINDOW").trim_end(), " WINDOW                 BORDERLESS > NEXT: < WINDOWED >");
        menu.press(RIGHT);
        assert_eq!(line(&menu, " WINDOW").trim_end(), " WINDOW               < BORDERLESS > *        RESTART");
        check(&menu_lines(&menu, &Extra::default()), COLUMNS);
        // The longest pair there is fits, picked and changed.
        for (i, s) in SETTINGS.iter().enumerate().filter(|(_, s)| s.when != When::Live) {
            let longest = |skip: usize| (0..s.choices.len()).filter(|&c| c != skip).max_by_key(|&c| s.choices[c].label.len()).unwrap();
            let now = longest(usize::MAX);
            let next = longest(now);
            let mut running = vec![Some(0); SETTINGS.len()];
            running[i] = Some(now);
            // (saved one off `next`, so that picking `next` is a pending change)
            let before = if next > 0 { next - 1 } else { next + 1 };
            let mut saved = vec![0; SETTINGS.len()];
            saved[i] = before;
            let mut menu = Menu::new(saved, running);
            menu.press(TOGGLE);
            while menu.page() != s.page {
                menu.press(NEXT);
            }
            while menu.row() != Row::Setting(i) {
                menu.press(DOWN);
            }
            menu.press(if next > before { RIGHT } else { LEFT });
            let said = line(&menu, &format!(" {}", s.label));
            assert!(next == now || said.trim_end().ends_with(&format!("< {} > *", s.choices[next].label)), "{said:?}");
        }
    }

    /// No tag and no pending choice is in the problem colour, on any page.
    #[test]
    fn settings_pages_never_use_the_problem_colour() {
        let mut menu = Menu::new(vec![0; SETTINGS.len()], vec![None; SETTINGS.len()]);
        menu.press(TOGGLE);
        for _ in PAGES {
            for _ in 0..12 {
                menu.press(DOWN);
                menu.press(RIGHT);
                let lines = menu_lines(&menu, &Extra::default());
                assert!(lines.iter().all(|l| l.spans.iter().all(|(_, c)| *c != PROBLEM)), "{:?}", menu.page());
            }
            menu.press(NEXT);
        }
    }

    #[test]
    fn no_help_and_no_usual_info_is_cut() {
        for s in SETTINGS {
            let help = format!("THIS RUN: RAYCAST (EMULATION). {}", s.hint);
            assert!(wrap(&help, COLUMNS - 2).len() <= HELP, "{}", s.label);
        }
        // the longest the STATUS page gets on a usual PC (`super::super::info`), a problem and all
        let info = [
            "",
            "ON (RAYCAST, EMULATION)",
            "ULTRAPERFORMANCE + RAY RECONSTRUCTION",
            "1440P, SERIES X",
            "DLSS, 4.0 FRAMES SHOWN A REAL ONE",
            "",
            "100 FPS, 10.0 MS, 1% LOW 100, WORST 100 MS",
            "SHADERS BEING MADE (10000 TO GO)",
            "SHARED MEMORY 10.4/10.4 GB FULL",
            "",
            "NVIDIA GEFORCE RTX 4080 SUPER",
            "32.0.15.6614",
            "17.9 OF 21.2 GB (100%), SHARED 10.4 GB",
            "100.0 GB (100.0 GB IN RAM)",
            "0.8.2 (COMMIT 01234567)",
            "10000 MB (BLAS 10000 OF 10000 MB)",
            "NORMAL TIER (AUTO)",
            "MESH FALLBACK (COMPUTE, THEN A DRAW)",
        ];
        assert!(info.iter().map(|v| wrap(v, COLUMNS - INFO_AT - 1).len().max(1)).sum::<usize>() <= BODY);
    }
}
