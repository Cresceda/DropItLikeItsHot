//! The menu's keys: what the keyboard and the pad hold, turned into presses
//! (with repeats while an arrow is held), the pad's two-button hold that
//! opens the menu, and the gate that keeps the title from seeing any of it
//! while the menu is open and until those keys are let go after it closed.

/// Presses the menu acts on, as bits.
pub(crate) const TOGGLE: u16 = 1;
pub(crate) const UP: u16 = 1 << 1;
pub(crate) const DOWN: u16 = 1 << 2;
pub(crate) const LEFT: u16 = 1 << 3;
pub(crate) const RIGHT: u16 = 1 << 4;
pub(crate) const OK: u16 = 1 << 5;
pub(crate) const BACK: u16 = 1 << 6;
pub(crate) const PREV: u16 = 1 << 7;
pub(crate) const NEXT: u16 = 1 << 8;
/// F3: the stats panel shown or hidden (`super::panel`), menu open or not.
pub(crate) const PANEL: u16 = 1 << 9;
const ALL: [u16; 10] = [TOGGLE, UP, DOWN, LEFT, RIGHT, OK, BACK, PREV, NEXT, PANEL];
/// The presses that repeat while held.
const REPEATS: u16 = UP | DOWN | LEFT | RIGHT;

/// F1: the keyboard's key for the menu. The title never sees it.
pub const TOGGLE_KEY: u8 = 0x70;
/// F3: the stats panel's key. The title never sees it either.
pub const PANEL_KEY: u8 = 0x72;

/// Keyboard keys (virtual key, press).
const KEYS: [(u8, u16); 14] = [
    (TOGGLE_KEY, TOGGLE),
    (PANEL_KEY, PANEL),
    (0x26, UP),
    (0x28, DOWN),
    (0x25, LEFT),
    (0x27, RIGHT),
    (0x0D, OK),     // Enter
    (0x20, OK),     // Space
    (0x1B, BACK),   // Esc
    (0x08, BACK),   // Backspace
    (0x21, PREV),   // Page Up
    (0x22, NEXT),   // Page Down
    (b'Q', PREV),
    (b'E', NEXT),
];

/// Pad buttons as the input module numbers them (the title's gamepad
/// reading's bits).
pub(crate) const PAD_MENU: u32 = 0x1;
pub(crate) const PAD_VIEW: u32 = 0x2;
const PAD: [(u32, u16); 8] = [
    (0x4, OK),    // A
    (0x8, BACK),  // B
    (0x40, UP),   // D-pad
    (0x80, DOWN),
    (0x100, LEFT),
    (0x200, RIGHT),
    (0x400, PREV), // LB
    (0x800, NEXT), // RB
];
/// View and Menu held together this long open or close the menu.
pub(crate) const COMBO_MS: u64 = 1000;
/// A held arrow repeats after this, then this often.
const REPEAT_AFTER_MS: u64 = 400;
const REPEAT_EVERY_MS: u64 = 90;
/// After the menu closed, the title sees nothing until the menu's keys are
/// let go, or at the latest after this.
const DRAIN_MS: u64 = 3000;

/// What the keyboard and pad hold, as presses (pad combo not included).
pub(crate) fn held(keys: &[u8], pad: u32) -> u16 {
    let from_keys = KEYS.iter().filter(|(vk, _)| keys.contains(vk)).fold(0, |all, (_, p)| all | p);
    PAD.iter().filter(|(bit, _)| pad & bit != 0).fold(from_keys, |all, (_, p)| all | p)
}

/// Whether any key or button the menu uses is held.
pub(crate) fn any_held(keys: &[u8], pad: u32) -> bool {
    held(keys, pad) != 0 || pad & (PAD_MENU | PAD_VIEW) != 0
}

/// Presses from what is held, poll after poll.
#[derive(Debug, Default)]
pub(crate) struct Reader {
    held: u16,
    /// Per press: when it went down, and when it last repeated.
    down_at: [u64; 10],
    repeated_at: [u64; 10],
    /// Since when View and Menu are held together, and whether that hold
    /// already toggled.
    combo_since: Option<u64>,
    combo_done: bool,
}

impl Reader {
    /// The presses of this poll at `now` (milliseconds).
    pub(crate) fn step(&mut self, keys: &[u8], pad: u32, now: u64) -> u16 {
        let held = held(keys, pad);
        let mut out = 0;
        for (i, bit) in ALL.iter().enumerate() {
            let is = held & bit != 0;
            let was = self.held & bit != 0;
            if is && !was {
                out |= bit;
                self.down_at[i] = now;
                self.repeated_at[i] = now;
            } else if is && bit & REPEATS != 0 {
                let since = now.saturating_sub(self.down_at[i]);
                if since >= REPEAT_AFTER_MS && now.saturating_sub(self.repeated_at[i]) >= REPEAT_EVERY_MS {
                    out |= bit;
                    self.repeated_at[i] = now;
                }
            }
        }
        self.held = held;
        if pad & (PAD_MENU | PAD_VIEW) == PAD_MENU | PAD_VIEW {
            let since = *self.combo_since.get_or_insert(now);
            if !self.combo_done && now.saturating_sub(since) >= COMBO_MS {
                self.combo_done = true;
                out |= TOGGLE;
            }
        } else {
            self.combo_since = None;
            self.combo_done = false;
        }
        out
    }
}

/// Whether the title's input is held back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Gate {
    #[default]
    Closed,
    Open,
    /// The menu closed at that time; its keys may still be held.
    Draining(u64),
}

impl Gate {
    /// Whether the title sees nothing at this poll: the menu is `open`, or
    /// it closed and the menu's keys are still `held`.
    pub(crate) fn swallow(&mut self, open: bool, held: bool, now: u64) -> bool {
        *self = match (*self, open) {
            (_, true) => Gate::Open,
            (Gate::Open, false) => Gate::Draining(now),
            (Gate::Draining(at), false) if held && now.saturating_sub(at) < DRAIN_MS => Gate::Draining(at),
            _ => Gate::Closed,
        };
        *self != Gate::Closed
    }
}

/// The mouse's position while the title must not see it move: held still
/// while the menu is open, and afterwards moved on from there (the motion
/// made meanwhile is never reported, so the view does not jump).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Still {
    offset: (i64, i64),
    held_at: Option<(i64, i64)>,
}

impl Still {
    pub const fn new() -> Still {
        Still { offset: (0, 0), held_at: None }
    }

    /// The position to report for the host's `raw` one.
    pub fn position(&mut self, raw: (i64, i64), swallow: bool) -> (i64, i64) {
        let moved = (raw.0 - self.offset.0, raw.1 - self.offset.1);
        match (swallow, self.held_at) {
            (true, None) => {
                self.held_at = Some(moved);
                moved
            }
            (true, Some(at)) => at,
            (false, Some(at)) => {
                self.offset = (raw.0 - at.0, raw.1 - at.1);
                self.held_at = None;
                at
            }
            (false, None) => moved,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_presses_once_and_arrows_repeat() {
        let mut r = Reader::default();
        assert_eq!(r.step(&[0x0D], 0, 0), OK);
        assert_eq!(r.step(&[0x0D], 0, 1000), 0, "Enter does not repeat");
        assert_eq!(r.step(&[], 0, 1010), 0);
        assert_eq!(r.step(&[0x28], 0, 2000), DOWN);
        assert_eq!(r.step(&[0x28], 0, 2300), 0);
        assert_eq!(r.step(&[0x28], 0, 2400), DOWN, "repeats after 400 ms");
        assert_eq!(r.step(&[0x28], 0, 2450), 0);
        assert_eq!(r.step(&[0x28], 0, 2490), DOWN, "then every 90 ms");
    }

    #[test]
    fn keyboard_and_pad_name_the_same_presses() {
        assert_eq!(held(&[TOGGLE_KEY, 0x1B, b'Q'], 0), TOGGLE | BACK | PREV);
        assert_eq!(held(&[PANEL_KEY], 0), PANEL);
        assert_eq!(held(&[], 0x4 | 0x40 | 0x800), OK | UP | NEXT);
        assert_eq!(held(&[b'W', 0x41], 0x1000), 0, "keys the menu does not use");
        assert!(any_held(&[], PAD_VIEW));
        assert!(!any_held(b"W", 0x1000));
    }

    #[test]
    fn view_and_menu_held_a_second_toggle_once() {
        let mut r = Reader::default();
        let both = PAD_VIEW | PAD_MENU;
        assert_eq!(r.step(&[], both, 0), 0);
        assert_eq!(r.step(&[], both, 999), 0);
        assert_eq!(r.step(&[], both, 1000), TOGGLE);
        assert_eq!(r.step(&[], both, 5000), 0, "once per hold");
        assert_eq!(r.step(&[], PAD_VIEW, 5001), 0);
        assert_eq!(r.step(&[], both, 5002), 0);
        assert_eq!(r.step(&[], both, 6002), TOGGLE, "a new hold toggles again");
        // one of them let go in the middle starts the second over
        assert_eq!(r.step(&[], PAD_MENU, 6003), 0);
        assert_eq!(r.step(&[], both, 6004), 0);
        assert_eq!(r.step(&[], PAD_MENU, 6900), 0);
        assert_eq!(r.step(&[], both, 7000), 0);
    }

    #[test]
    fn the_gate_holds_until_the_keys_are_let_go() {
        let mut g = Gate::default();
        assert!(!g.swallow(false, true, 0), "closed: everything goes to the title");
        assert!(g.swallow(true, true, 10));
        assert!(g.swallow(true, false, 20));
        // closed with Esc still held
        assert!(g.swallow(false, true, 30));
        assert!(g.swallow(false, true, 500));
        assert!(!g.swallow(false, false, 600), "let go");
        assert_eq!(g, Gate::Closed);
        // a key held for ever is given back after a while
        assert!(g.swallow(true, true, 1000));
        assert!(g.swallow(false, true, 1100));
        assert!(g.swallow(false, true, 1100 + DRAIN_MS - 1));
        assert!(!g.swallow(false, true, 1100 + DRAIN_MS));
    }

    #[test]
    fn the_mouse_stands_still_while_held_and_does_not_jump_after() {
        let mut s = Still::default();
        assert_eq!(s.position((10, 5), false), (10, 5));
        assert_eq!(s.position((12, 5), true), (12, 5));
        assert_eq!(s.position((50, 40), true), (12, 5));
        assert_eq!(s.position((60, 40), false), (12, 5), "no jump when it is given back");
        assert_eq!(s.position((61, 42), false), (13, 7), "and moves on from there");
        // a second hold keeps the first's offset
        assert_eq!(s.position((70, 42), true), (22, 7));
        assert_eq!(s.position((70, 42), false), (22, 7));
        assert_eq!(s.position((71, 42), false), (23, 7));
    }
}
