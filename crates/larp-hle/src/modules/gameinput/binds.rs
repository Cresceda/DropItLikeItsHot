//! `controls.ini`'s bindings for the keyboard and mouse pad (`mouse.rs`): which keys,
//! mouse buttons and wheel notches press which pad input, and how.
//!
//! A line is `action = keys | how`: keys separated by commas (`Ctrl, C`), each a
//! key (A-Z, 0-9, F1-F24, Num0-Num9, Space, Shift, Ctrl, Alt, Tab, Enter, Esc,
//! Backspace, CapsLock, Up/Down/Left/Right, Insert, Delete, Home, End, PgUp, PgDn,
//! `; = , - . / ` [ \ ] '` or their names Semicolon .. Quote), a mouse button
//! (Mouse1-Mouse5) or a wheel notch (WheelUp, WheelDown); nothing leaves the
//! action unbound. How: `held` (the pad input while the key is, the default), `tap`
//! (a short press for each press of the key), `long` (held at least `long_press_ms`,
//! 600, for each press) or `toggle` (each press switches it on or off).
//!
//! The defaults follow the owner's keymap (`keymap.ini` of another larp build's F11
//! mapper, preset 6: its [general], [foot] and [menu] keys). A key bound in the file
//! leaves the defaults it had (`melee = Mouse4`: Mouse4 no longer opens the weapon
//! wheel). A trigger bound to keys alone keeps its mouse button (RMB aims, LMB
//! shoots) unless bound to another mouse button.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::{A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP, VIEW, X, Y};

/// Virtual keys for a wheel notch (unassigned in Windows).
pub(super) const WHEEL_UP: u8 = 0x0E;
pub(super) const WHEEL_DOWN: u8 = 0x0F;
/// How long a `tap` (and a wheel notch) holds the pad input.
const TAP: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Held,
    Tap,
    Long,
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dir {
    Up,
    Down,
    Left,
    Right,
}

/// The pad input an action presses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Out {
    Buttons(u32),
    LeftTrigger,
    RightTrigger,
    LeftStick(Dir),
    RightStick(Dir),
}

/// An action: its names in the file (the first is its own; the rest are other
/// builds' names for it), its default keys and how, and what it presses.
struct Action {
    names: &'static [&'static str],
    keys: &'static [&'static str],
    mode: Mode,
    out: Out,
}

const fn a(names: &'static [&'static str], keys: &'static [&'static str], mode: Mode, out: Out) -> Action {
    Action { names, keys, mode, out }
}

use Mode::{Held, Long, Tap};
use Out::{Buttons as P, LeftTrigger, RightTrigger};

/// Every action. Pad inputs marked "assumed" are the usual Rockstar pad layout's
/// (GTA V), not yet seen in this game; `pad_*` binds any pad input directly.
const ACTIONS: &[Action] = &[
    // [general]
    a(&["menu", "pause", "start"], &["Esc"], Held, P(MENU)),
    a(&["map", "view"], &["M"], Held, P(VIEW)),
    a(&["weapon_wheel", "weapon_menu"], &["Tab", "Mouse4"], Held, P(LEFT_SHOULDER)),
    // Tapped: the phone; held: its waink (the same pad button).
    a(&["phone", "waink"], &["Y"], Held, P(UP)),
    a(&["partner_menu"], &["B"], Held, P(DOWN)),  // assumed: D-pad Down held
    a(&["detonate"], &["J"], Tap, P(LEFT)),       // assumed: D-pad Left
    a(&["radio"], &[".", "/"], Tap, P(LEFT)),     // assumed: D-pad Left
    a(&["radio_menu"], &[], Held, P(LEFT_SHOULDER)), // assumed: LB held (R is reload)
    a(&["look_behind"], &["Mouse3"], Held, P(RIGHT_STICK)),
    a(&["focus"], &["T"], Held, P(LEFT_STICK | RIGHT_STICK)),
    a(&["rs_up", "look_up"], &[], Held, Out::RightStick(Dir::Up)),
    a(&["rs_down", "look_down"], &[], Held, Out::RightStick(Dir::Down)),
    a(&["rs_left", "look_left"], &[], Held, Out::RightStick(Dir::Left)),
    a(&["rs_right", "look_right"], &[], Held, Out::RightStick(Dir::Right)),
    // [foot]
    a(&["move_up", "move_forward"], &["W"], Held, Out::LeftStick(Dir::Up)),
    a(&["move_down", "move_back"], &["S"], Held, Out::LeftStick(Dir::Down)),
    a(&["move_left"], &["A"], Held, Out::LeftStick(Dir::Left)),
    a(&["move_right"], &["D"], Held, Out::LeftStick(Dir::Right)),
    a(&["sprint", "run"], &["Shift"], Held, P(A)),
    a(&["jump"], &["Space"], Held, P(X)),
    a(&["crouch"], &["Ctrl", "C"], Held, P(LEFT_STICK)),
    a(&["rest"], &["Z"], Long, P(LEFT_STICK)), // assumed: L3 held
    a(&["enter_vehicle", "enter_exit"], &["F"], Held, P(Y)),
    a(&["melee"], &["V"], Held, P(B)),
    a(&["reload"], &["R"], Held, P(B)),
    a(&["aim", "aim_key"], &["Mouse2"], Held, LeftTrigger),
    a(&["shoot", "shoot_key"], &["Mouse1"], Held, RightTrigger),
    a(&["cover"], &["Q"], Held, P(RIGHT_SHOULDER)),
    a(&["interact"], &[], Held, P(RIGHT)),
    // [vehicle] keys that are no on-foot key's (one layout: no vehicle context)
    a(&["horn"], &["H"], Held, P(LEFT_STICK)),     // assumed: L3
    a(&["headlights"], &["L"], Tap, P(RIGHT)),     // assumed: D-pad Right
    // [menu]
    a(&["confirm", "select"], &["Enter"], Held, P(A)),
    a(&["cancel", "back"], &["Backspace"], Held, P(B)),
    a(&["dpad_up"], &["Up", "WheelUp"], Held, P(UP)),
    a(&["dpad_down"], &["Down", "WheelDown"], Held, P(DOWN)),
    a(&["dpad_left"], &["Left"], Held, P(LEFT)),
    a(&["dpad_right"], &["Right"], Held, P(RIGHT)),
    // Any pad input, directly.
    a(&["pad_a"], &[], Held, P(A)),
    a(&["pad_b"], &[], Held, P(B)),
    a(&["pad_x"], &["X"], Held, P(X)),
    a(&["pad_y"], &[], Held, P(Y)),
    a(&["pad_lb"], &[], Held, P(LEFT_SHOULDER)),
    a(&["pad_rb"], &["E", "Mouse5"], Held, P(RIGHT_SHOULDER)),
    a(&["pad_ls"], &[], Held, P(LEFT_STICK)),
    a(&["pad_rs"], &[], Held, P(RIGHT_STICK)),
    a(&["pad_view"], &[], Held, P(VIEW)),
    a(&["pad_menu"], &[], Held, P(MENU)),
    a(&["pad_lt"], &[], Held, LeftTrigger),
    a(&["pad_rt"], &[], Held, RightTrigger),
];

/// One binding: its keys, how, and the pad input.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Bind {
    pub(super) keys: Vec<u8>,
    pub(super) mode: Mode,
    pub(super) out: Out,
}

#[derive(Debug, Clone)]
pub(super) struct Binds {
    pub(super) list: Vec<Bind>,
    long: Duration,
}

/// `controls.ini`'s `key = value` lines (keys lowercased; `;` and `#` start a
/// comment, so `;` as a key is written `Semicolon`; `[section]` lines are skipped).
pub(super) fn parse_ini(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.split([';', '#']).next().unwrap_or("").split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect()
}

pub(super) fn is_mouse(vk: u8) -> bool {
    matches!(vk, 0x01 | 0x02 | 0x04 | 0x05 | 0x06)
}

/// A key's virtual key by its name.
pub(super) fn parse_vk(name: &str) -> Option<u8> {
    let s = name.trim().to_ascii_uppercase();
    if let [b] = s.as_bytes() {
        if b.is_ascii_alphanumeric() {
            return Some(*b);
        }
        return punctuation(*b as char);
    }
    let numbered = |prefix: &str, first: u8, count: u8| {
        s.strip_prefix(prefix).and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=count).contains(n)).map(|n| first + n - 1)
    };
    if let Some(vk) = numbered("F", 0x70, 24) {
        return Some(vk);
    }
    if let Some(n) = s.strip_prefix("NUM").and_then(|n| n.parse::<u8>().ok()).filter(|n| *n <= 9) {
        return Some(0x60 + n);
    }
    Some(match s.as_str() {
        "SPACE" => 0x20,
        "SHIFT" | "LSHIFT" => 0x10,
        "CTRL" | "LCTRL" | "CONTROL" => 0x11,
        "ALT" | "LALT" => 0x12,
        "TAB" => 0x09,
        "ENTER" | "RETURN" => 0x0D,
        "ESC" | "ESCAPE" => 0x1B,
        "BACKSPACE" | "BACK" => 0x08,
        "UP" => 0x26,
        "DOWN" => 0x28,
        "LEFT" => 0x25,
        "RIGHT" => 0x27,
        "CAPSLOCK" | "CAPS" => 0x14,
        "INSERT" | "INS" => 0x2D,
        "DELETE" | "DEL" => 0x2E,
        "HOME" => 0x24,
        "END" => 0x23,
        "PGUP" | "PAGEUP" => 0x21,
        "PGDN" | "PAGEDOWN" => 0x22,
        "SEMICOLON" => 0xBA,
        "EQUALS" => 0xBB,
        "COMMA" => 0xBC,
        "MINUS" => 0xBD,
        "PERIOD" => 0xBE,
        "SLASH" => 0xBF,
        "GRAVE" | "BACKTICK" => 0xC0,
        "LBRACKET" => 0xDB,
        "BACKSLASH" => 0xDC,
        "RBRACKET" => 0xDD,
        "QUOTE" | "APOSTROPHE" => 0xDE,
        "MOUSE1" | "LMB" | "LEFTMOUSE" => 0x01,
        "MOUSE2" | "RMB" | "RIGHTMOUSE" => 0x02,
        "MOUSE3" | "MMB" | "MIDDLEMOUSE" => 0x04,
        "MOUSE4" | "XBUTTON1" => 0x05,
        "MOUSE5" | "XBUTTON2" => 0x06,
        "WHEELUP" => WHEEL_UP,
        "WHEELDOWN" => WHEEL_DOWN,
        _ => return None,
    })
}

fn punctuation(c: char) -> Option<u8> {
    Some(match c {
        ';' => 0xBA,
        '=' => 0xBB,
        ',' => 0xBC,
        '-' => 0xBD,
        '.' => 0xBE,
        '/' => 0xBF,
        '`' => 0xC0,
        '[' => 0xDB,
        '\\' => 0xDC,
        ']' => 0xDD,
        '\'' => 0xDE,
        _ => return None,
    })
}

/// A value: its keys and its how (`None`: not said). Keys that do not read
/// (a combination like `Shift+E`, which this format has not) are left out, said once.
fn parse_value(text: &str) -> (Vec<u8>, Option<Mode>) {
    let (keys, how) = match text.split_once('|') {
        Some((keys, how)) => (keys, Some(how.trim().to_ascii_lowercase())),
        None => (text, None),
    };
    let mode = how.as_deref().and_then(|how| match how {
        "held" | "hold" => Some(Mode::Held),
        "tap" => Some(Mode::Tap),
        "long" => Some(Mode::Long),
        "toggle" => Some(Mode::Toggle),
        _ => {
            tracing::warn!("controls.ini: `{how}` is not tap, long, held or toggle; held");
            None
        }
    });
    let mut found = Vec::new();
    for key in keys.split(',').map(str::trim).filter(|k| !k.is_empty()) {
        match parse_vk(key) {
            Some(vk) if !found.contains(&vk) => found.push(vk),
            Some(_) => {}
            None => tracing::warn!("controls.ini: `{key}` is not a key this reader knows (no combinations); left out"),
        }
    }
    (found, mode)
}

impl Binds {
    /// The bindings `controls.ini`'s lines `custom` give, over the defaults.
    pub(super) fn from_ini(custom: &HashMap<String, String>) -> Binds {
        let mut list = Vec::new();
        // Keys the file binds, which leave the defaults they had.
        let mut taken: Vec<u8> = Vec::new();
        let mut from_file = Vec::new();
        for action in ACTIONS {
            let values: Vec<&String> = action.names.iter().filter_map(|n| custom.get(*n)).collect();
            let defaults: Vec<u8> = action.keys.iter().filter_map(|k| parse_vk(k)).collect();
            if values.is_empty() {
                list.push(Bind { keys: defaults, mode: action.mode, out: action.out });
                from_file.push(false);
                continue;
            }
            let mut keys = Vec::new();
            let mut mode = None;
            for value in values {
                let (more, how) = parse_value(value);
                for k in more {
                    if !keys.contains(&k) {
                        keys.push(k);
                    }
                }
                mode = mode.or(how);
            }
            taken.extend(keys.iter().copied());
            // A trigger bound to keys alone keeps its mouse button.
            if matches!(action.out, LeftTrigger | RightTrigger) && !keys.iter().any(|&k| is_mouse(k)) {
                keys.extend(defaults);
            }
            list.push(Bind { keys, mode: mode.unwrap_or(action.mode), out: action.out });
            from_file.push(true);
        }
        for (bind, from_file) in list.iter_mut().zip(from_file) {
            if !from_file {
                bind.keys.retain(|k| !taken.contains(k));
            }
        }
        let long = custom
            .get("long_press_ms")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|ms| (100..=5000).contains(ms))
            .unwrap_or(600);
        Binds { list, long: Duration::from_millis(long) }
    }

    /// The keys bound to `out`, in the actions' order.
    pub(super) fn keys_of(&self, out: Out) -> Vec<u8> {
        let mut keys = Vec::new();
        for bind in self.list.iter().filter(|b| b.out == out) {
            for &k in &bind.keys {
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
        }
        keys
    }
}

/// What the bound keys press, a poll's worth.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(super) struct Pressed {
    pub(super) buttons: u32,
    pub(super) left_trigger: f32,
    pub(super) right_trigger: f32,
    pub(super) left: [f32; 2],
    pub(super) right: [f32; 2],
}

/// Each binding's state between polls: whether its keys were down, until when a
/// tap or long press holds, whether a toggle is on.
#[derive(Debug, Default, Clone)]
pub(super) struct State {
    each: Vec<(bool, Option<Instant>, bool)>,
}

impl State {
    pub(super) const fn new() -> State {
        State { each: Vec::new() }
    }

    /// A poll: `held(vk)` whether a key or mouse button is down, `notch(vk)` whether
    /// a wheel notch of `vk` came since the last poll.
    pub(super) fn step(&mut self, binds: &Binds, held: impl Fn(u8) -> bool, notch: impl Fn(u8) -> bool, now: Instant) -> Pressed {
        self.each.resize(binds.list.len(), (false, None, false));
        let mut out = Pressed::default();
        for (bind, (was, until, on)) in binds.list.iter().zip(self.each.iter_mut()) {
            let down = bind.keys.iter().any(|&k| held(k));
            let notched = bind.keys.iter().any(|&k| notch(k));
            if (down && !*was) || notched {
                match bind.mode {
                    Mode::Held if notched => *until = Some(now + TAP),
                    Mode::Held => {}
                    Mode::Tap => *until = Some(now + TAP),
                    Mode::Long => *until = Some(now + binds.long),
                    Mode::Toggle => *on = !*on,
                }
            }
            *was = down;
            let pulse = until.is_some_and(|t| now < t);
            let active = match bind.mode {
                Mode::Held | Mode::Long => down || pulse,
                Mode::Tap => pulse,
                Mode::Toggle => *on,
            };
            if !active {
                continue;
            }
            let stick = |axes: &mut [f32; 2], dir: Dir| match dir {
                Dir::Up => axes[1] += 1.0,
                Dir::Down => axes[1] -= 1.0,
                Dir::Left => axes[0] -= 1.0,
                Dir::Right => axes[0] += 1.0,
            };
            match bind.out {
                Out::Buttons(b) => out.buttons |= b,
                LeftTrigger => out.left_trigger = 1.0,
                RightTrigger => out.right_trigger = 1.0,
                Out::LeftStick(dir) => stick(&mut out.left, dir),
                Out::RightStick(dir) => stick(&mut out.right, dir),
            }
        }
        for axes in [&mut out.left, &mut out.right] {
            for v in axes.iter_mut() {
                *v = v.clamp(-1.0, 1.0);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binds(text: &str) -> Binds {
        Binds::from_ini(&parse_ini(text))
    }

    fn keys(b: &Binds, name: &str) -> Vec<u8> {
        let i = ACTIONS.iter().position(|a| a.names[0] == name).unwrap();
        b.list[i].keys.clone()
    }

    fn vk(name: &str) -> u8 {
        parse_vk(name).unwrap()
    }

    #[test]
    fn keys_modes_and_two_keys() {
        assert_eq!(parse_value("Ctrl, C | tap"), (vec![0x11, b'C'], Some(Mode::Tap)));
        assert_eq!(parse_value(".,  / | tap"), (vec![0xBE, 0xBF], Some(Mode::Tap)));
        assert_eq!(parse_value("Z | long"), (vec![b'Z'], Some(Mode::Long)));
        assert_eq!(parse_value("U | toggle"), (vec![b'U'], Some(Mode::Toggle)));
        assert_eq!(parse_value(" | held"), (vec![], Some(Mode::Held)));
        assert_eq!(parse_value("Shift+E, WheelUp"), (vec![WHEEL_UP], None));
        assert_eq!(parse_vk("F24"), Some(0x87));
        assert_eq!(parse_vk("Num7"), Some(0x67));
        assert_eq!(parse_vk("Semicolon"), Some(0xBA));
        assert_eq!(parse_vk("F25"), None);
        let b = binds("crouch = Ctrl, C | tap\nrest = Z | long\nholster_x = X\n");
        let i = ACTIONS.iter().position(|a| a.names[0] == "crouch").unwrap();
        assert_eq!(b.list[i], Bind { keys: vec![0x11, b'C'], mode: Mode::Tap, out: P(LEFT_STICK) });
    }

    /// The defaults are the owner's keymap (preset 6): [general], [foot], [menu].
    #[test]
    fn defaults_are_the_keymap() {
        let b = binds("");
        let want: &[(&str, &[&str])] = &[
            ("menu", &["Esc"]),
            ("map", &["M"]),
            ("weapon_wheel", &["Tab", "Mouse4"]),
            ("phone", &["Y"]),
            ("partner_menu", &["B"]),
            ("detonate", &["J"]),
            ("radio", &[".", "/"]),
            ("look_behind", &["Mouse3"]),
            ("focus", &["T"]),
            ("move_up", &["W"]),
            ("move_down", &["S"]),
            ("move_left", &["A"]),
            ("move_right", &["D"]),
            ("sprint", &["Shift"]),
            ("jump", &["Space"]),
            ("crouch", &["Ctrl", "C"]),
            ("rest", &["Z"]),
            ("enter_vehicle", &["F"]),
            ("melee", &["V"]),
            ("reload", &["R"]),
            ("aim", &["Mouse2"]),
            ("shoot", &["Mouse1"]),
            ("cover", &["Q"]),
            ("horn", &["H"]),
            ("headlights", &["L"]),
            ("confirm", &["Enter"]),
            ("cancel", &["Backspace"]),
            ("dpad_up", &["Up", "WheelUp"]),
            ("dpad_down", &["Down", "WheelDown"]),
            ("pad_x", &["X"]),
            ("pad_rb", &["E", "Mouse5"]),
        ];
        for (name, k) in want {
            assert_eq!(keys(&b, name), k.iter().map(|k| vk(k)).collect::<Vec<_>>(), "{name}");
        }
        let mode = |name: &str| b.list[ACTIONS.iter().position(|a| a.names[0] == name).unwrap()].mode;
        assert_eq!((mode("rest"), mode("radio"), mode("crouch")), (Mode::Long, Mode::Tap, Mode::Held));
        // No key twice among the defaults, but for the keys two actions share on purpose.
        let mut seen = HashMap::new();
        for bind in &b.list {
            for k in &bind.keys {
                *seen.entry(*k).or_insert(0) += 1;
            }
        }
        assert!(seen.iter().all(|(_, n)| *n == 1), "{seen:?}");
    }

    #[test]
    fn a_bound_key_leaves_its_defaults_and_triggers_keep_their_mouse_button() {
        let b = binds("melee = Mouse4\n");
        assert_eq!(keys(&b, "melee"), vec![0x05]);
        assert_eq!(keys(&b, "weapon_wheel"), vec![0x09]);
        let b = binds("aim_key = Z\nshoot_key = Mouse4\n");
        assert_eq!(keys(&b, "aim"), vec![b'Z', 0x02]);
        assert_eq!(keys(&b, "rest"), Vec::<u8>::new());
        assert_eq!(keys(&b, "shoot"), vec![0x05]);
        // Two names of one action: their keys together.
        let b = binds("menu = Esc\npause = P\n");
        assert_eq!(keys(&b, "menu"), vec![0x1B, b'P']);
    }

    #[test]
    fn modes_over_polls() {
        let b = binds("pad_a = A | tap\npad_b = B | long\npad_y = Y | toggle\npad_x = X\nlong_press_ms = 300\n");
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut s = State::default();
        let at = |s: &mut State, down: &[u8], t: Instant| s.step(&b, |k| down.contains(&k), |_| false, t).buttons;
        // Held: while down.
        assert_eq!(at(&mut s, b"X", ms(0)) & X, X);
        assert_eq!(at(&mut s, &[], ms(10)) & X, 0);
        // Tap: 100 ms whatever the key does.
        assert_eq!(at(&mut s, b"A", ms(20)) & A, A);
        assert_eq!(at(&mut s, b"A", ms(200)) & A, 0);
        assert_eq!(at(&mut s, &[], ms(210)) & A, 0);
        // Long: 300 ms for a short press, longer while held.
        assert_eq!(at(&mut s, b"B", ms(300)) & B, B);
        assert_eq!(at(&mut s, &[], ms(400)) & B, B);
        assert_eq!(at(&mut s, &[], ms(601)) & B, 0);
        // Toggle: each press.
        assert_eq!(at(&mut s, b"Y", ms(700)) & Y, Y);
        assert_eq!(at(&mut s, &[], ms(710)) & Y, Y);
        assert_eq!(at(&mut s, b"Y", ms(720)) & Y, 0);
        // A wheel notch is a short press, even of a held binding.
        let p = s.step(&b, |_| false, |k| k == WHEEL_UP, ms(800));
        assert_eq!(p.buttons & UP, UP);
        assert_eq!(s.step(&b, |_| false, |_| false, ms(850)).buttons & UP, UP);
        assert_eq!(s.step(&b, |_| false, |_| false, ms(950)).buttons & UP, 0);
    }

    #[test]
    fn sticks_and_triggers() {
        let b = binds("rs_left = J\n");
        let mut s = State::default();
        let p = s.step(&b, |k| [b'W', b'D', b'J', 0x02].contains(&k), |_| false, Instant::now());
        assert_eq!((p.left, p.right, p.left_trigger, p.right_trigger), ([1.0, 1.0], [-1.0, 0.0], 1.0, 0.0));
        // J was detonate's: no longer.
        assert_eq!(keys(&b, "detonate"), Vec::<u8>::new());
    }
}
