//! The menu and the frame-rate overlay as lines of coloured text
//! ([`super::font::Line`]): always [`LINES`] lines of the menu, so its
//! picture keeps one size.

use super::font::{ACCENT, AMBER, BAR, DIM, GREEN, Line, ORANGE, WHITE, fit, wrap};
use super::lang::tr;
use super::model::{Menu, PAGES, Row, SETTINGS, TOOLS, When, rows};

/// The menu's characters a line, and its lines.
pub(crate) const COLUMNS: usize = 62;
pub(crate) const LINES: usize = 30;
/// The overlay's characters a line.
pub(crate) const OVERLAY_COLUMNS: usize = 30;
#[cfg(test)]
const OVERLAY_LINES: usize = 2;

/// Columns of a setting's line: its name, its choice, when it applies.
const VALUE_AT: usize = 22;
const TAG_AT: usize = 47;
/// Lines of the page's own part (between the tabs and the help).
const BODY: usize = 20;
/// Lines of what the line picked does.
const HELP: usize = 5;
/// The INFO page's values' column.
const INFO_AT: usize = 16;

/// What the menu shows besides its settings.
#[derive(Clone, Debug, Default)]
pub(crate) struct Extra {
    /// The INFO page: (name, value) lines.
    pub(crate) info: Vec<(String, String)>,
    /// The last thing done (saved, a tool's result).
    pub(crate) status: String,
    /// Per setting: what this run uses, in words, when it is not one of the
    /// choices or differs from the one saved.
    pub(crate) running: Vec<Option<String>>,
}

fn tag_colour(when: When) -> super::font::Rgba {
    match when {
        When::Live => GREEN,
        When::NextStart => AMBER,
        When::Restart => ORANGE,
    }
}

/// The menu's lines.
pub(crate) fn menu_lines(menu: &Menu, extra: &Extra) -> Vec<Line> {
    let mut out = Vec::with_capacity(LINES);
    out.push(Line::text(format!(" {}", tr("DILIH SETTINGS")), ACCENT).at(COLUMNS - 12, tr("F1: CLOSE"), DIM));
    // the tabs
    let mut tabs = Line::text(" ", WHITE);
    for page in PAGES {
        let name = tr(page.name());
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
                let label = tr(s.choices[menu.shown(i)].label);
                let value = if row == picked { format!("< {label} >") } else { format!("  {label}") };
                let colour = if menu.is_pending(i) { AMBER } else { WHITE };
                let value = if menu.is_pending(i) { format!("{value} *") } else { value };
                let mut line = Line::text(format!(" {}", tr(s.label)), WHITE)
                    .at(VALUE_AT, fit(&value, TAG_AT - VALUE_AT - 1), colour)
                    .at(TAG_AT, tr(s.when.tag()), tag_colour(s.when));
                if row == picked {
                    line = line.with_bar(BAR);
                }
                body.push(line);
            }
            Row::Tool(tool) => {
                let name = TOOLS.iter().find(|(t, _, _)| *t == tool).map_or("", |(_, n, _)| tr(n));
                let mut line = Line::text(format!(" {}", if row == picked { format!("> {name}") } else { format!("  {name}") }), WHITE);
                if row == picked {
                    line = line.with_bar(BAR);
                }
                body.push(line);
            }
        }
    }
    if menu.page() == super::model::Page::Info {
        for (name, value) in &extra.info {
            let mut first = true;
            for part in wrap(value, COLUMNS - INFO_AT - 1) {
                let head = if first { format!(" {name}") } else { String::new() };
                body.push(Line::text(head, DIM).at(INFO_AT, part, WHITE));
                first = false;
            }
        }
    }
    body.truncate(BODY);
    body.resize(BODY, Line::blank());
    out.extend(body);
    // what the line picked does
    let help = match picked {
        Row::Tabs => tr("LEFT/RIGHT: ANOTHER PAGE. DOWN: ITS SETTINGS.").to_owned(),
        Row::Setting(i) => {
            let s = &SETTINGS[i];
            match extra.running.get(i).cloned().flatten() {
                Some(now) => format!("{} {now}. {}", tr("THIS RUN:"), tr(s.hint)),
                None => tr(s.hint).to_owned(),
            }
        }
        Row::Tool(tool) => TOOLS.iter().find(|(t, _, _)| *t == tool).map_or("", |(_, _, h)| tr(h)).to_owned(),
    };
    let mut help: Vec<Line> = wrap(&help, COLUMNS - 2).into_iter().map(|l| Line::text(format!(" {l}"), DIM)).collect();
    help.truncate(HELP);
    help.resize(HELP, Line::blank());
    out.extend(help);
    out.push(Line::text(format!(" {}", fit(&extra.status, COLUMNS - 2)), GREEN));
    let pending = menu.pending_count();
    let keys = if pending > 0 {
        format!(" ENTER/A: APPLY {pending} CHANGE{}   ESC/B: DROP AND CLOSE", if pending == 1 { "" } else { "S" })
    } else {
        " ARROWS/D-PAD  LEFT/RIGHT CHANGE  ENTER/A APPLY  ESC/B CLOSE".to_owned()
    };
    out.push(Line::text(fit(&keys, COLUMNS), if pending > 0 { AMBER } else { DIM }));
    debug_assert_eq!(out.len(), LINES);
    out
}

/// The overlay's lines from a stretch of frames: frames a second, ms a
/// frame, and per frame the ms spent preparing submissions and waiting for
/// the GPU.
pub(crate) fn overlay_lines(fps: f64, frame_ms: f64, prepare_ms: f64, gpu_wait_ms: f64) -> Vec<Line> {
    vec![
        Line::text(format!(" {fps:5.1} FPS"), WHITE).at(16, format!("{frame_ms:5.1} MS"), ACCENT),
        Line::text(format!(" CPU PREP {prepare_ms:4.1}"), DIM).at(16, format!("GPU WAIT {gpu_wait_ms:4.1}"), DIM),
    ]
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
                ("GPU".into(), "NVIDIA GEFORCE RTX 4080 SUPER (DRIVER 32.0.15.6614)".into()),
                ("SWITCHES".into(), "RT NATIVE DXR, DLSS BALANCED, FRAME GENERATION OFF, SHARPENING CAS 0.70, LOW-VRAM AUTO".into()),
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
        for page in [Page::Picture, Page::Performance, Page::Detail, Page::Controls] {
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
    fn the_info_page_wraps_long_values_under_their_value_column() {
        let mut menu = Menu::new(vec![0; SETTINGS.len()], vec![None; SETTINGS.len()]);
        menu.press(TOGGLE);
        while menu.page() != Page::Info {
            menu.press(NEXT);
        }
        let long = "A ".repeat(40);
        let extra = Extra { info: vec![("LONG".into(), long)], ..Extra::default() };
        let t = text(&menu_lines(&menu, &extra));
        assert!(t[3].starts_with(" LONG"));
        assert!(t[4].starts_with(&" ".repeat(INFO_AT)), "{:?}", t[4]);
    }

    #[test]
    fn no_help_and_no_usual_info_is_cut() {
        for s in SETTINGS {
            let help = format!("THIS RUN: RAYCAST (EMULATION). {}", s.hint);
            assert!(wrap(&help, COLUMNS - 2).len() <= HELP, "{}", s.label);
        }
        // (the DETAIL page's rows are on the INFO page only where they are not stock: none here)
        let run: Vec<String> = SETTINGS
            .iter()
            .filter(|s| s.page != Page::Controls && !matches!(s.id, super::super::model::Id::Detail(_)))
            .map(|s| format!("{} {}", s.label, s.choices.iter().map(|c| c.label).max_by_key(|l| l.len()).unwrap()))
            .collect();
        // the longest the INFO page gets on a usual PC (`super::super::info`)
        let info = [
            "0.8.2 (COMMIT 01234567)",
            "NVIDIA GEFORCE RTX 4080 SUPER (DRIVER 32.0.15.6614)",
            "17.9 OF 21.2 GB BUDGET (100%), SHARED 10.4 GB",
            "10000 MB (BLAS 10000 OF 10000 MB)",
            "NORMAL TIER (AUTO)",
            "100.0 GB (100.0 GB IN MEMORY)",
            &run.join(", "),
            "150 DILIH_ SWITCHES SET (ALL IN THE REPORT BUNDLE)",
        ];
        assert!(info.iter().map(|v| wrap(v, COLUMNS - INFO_AT - 1).len()).sum::<usize>() <= BODY);
    }

    #[test]
    fn the_overlay_fits() {
        let lines = overlay_lines(144.04, 6.94, 12.34, 99.9);
        assert_eq!(lines.len(), OVERLAY_LINES);
        check(&lines, OVERLAY_COLUMNS);
        assert_eq!(text(&lines)[0], " 144.0 FPS        6.9 MS");
        check(&overlay_lines(9999.0, 999.0, 999.0, 999.0), OVERLAY_COLUMNS);
    }
}
