//! Full Mouse & Keyboard support (`LARP_CONTROLS=auto|mnk|pad`), ported
//! from gamingwithhomie/larp (`6ad6d8778`, GPL-3.0-or-later). The keyboard
//! stand-in for a pad when `bindings.ini` (`mnk`, `LARP_MNK_BINDINGS`) is
//! not set; with it set, `mnk` has the keyboard and mouse and this is off.
//!
//! - Raw Input (`WM_INPUT`) mouse look mapped to the right analog stick
//! - Mouse buttons: LMB = Right Trigger (Shoot/Gas), RMB = Left Trigger (Aim/Brake),
//!   MMB = Right Stick Click, XButton1 = LB, XButton2 = RB; each bindable to any
//!   action in `controls.ini` (`Mouse1`..`Mouse5`), which then does only that
//!   (gamingwithhomie/larp d2a79dd64)
//! - `focus` (CapsLock) presses both sticks at once (LS+RS, Focus / Special),
//!   after gamingwithhomie/larp c5b085494 by greedtv92
//! - Scroll wheel: up = D-pad Left, down = D-pad Right (`LARP_WHEEL_SCROLL_INVERT`)
//! - PC GTA keybinds, changed by `controls.ini` (`LARP_CONTROLS_INI`, else the
//!   folder above `larp.exe`'s, else `larp.exe`'s own)
//! - Cursor captured on a click in the window (in `mnk` mode, or `auto` before a
//!   pad has pressed anything); let go on focus loss, `F10`, `F2`, `Alt+Tab`, or once a
//!   pad presses something (the keyboard and mouse no longer press the pad then)

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};

use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ControlsMode {
    Auto,
    Mnk,
    Pad,
}

pub(super) fn controls_mode() -> ControlsMode {
    static MODE: OnceLock<ControlsMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let v = std::env::var("LARP_CONTROLS")
            .or_else(|_| std::env::var("DARNER_CONTROLS"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match v.as_str() {
            "mnk" | "kbm" | "kb" | "mouse" | "keyboard" => ControlsMode::Mnk,
            "pad" | "controller" | "gamepad" => ControlsMode::Pad,
            _ => ControlsMode::Auto,
        }
    })
}

fn mnk_enabled() -> bool {
    controls_mode() != ControlsMode::Pad
}

static RAW_DX: AtomicI32 = AtomicI32::new(0);
static RAW_DY: AtomicI32 = AtomicI32::new(0);
static WHEEL_ACCUM: AtomicI32 = AtomicI32::new(0);
static MOUSE_BUTTONS: AtomicU32 = AtomicU32::new(0);
static CAPTURED: AtomicBool = AtomicBool::new(false);
/// The window raw input was last registered for.
static RAW_WINDOW: AtomicUsize = AtomicUsize::new(0);
static SENS_BITS: AtomicU32 = AtomicU32::new(0);
static INVERT_Y: AtomicBool = AtomicBool::new(false);
static WHEEL_INVERT: AtomicBool = AtomicBool::new(false);

const MB_LEFT: u32 = 1 << 0;
const MB_RIGHT: u32 = 1 << 1;
const MB_MIDDLE: u32 = 1 << 2;
const MB_X1: u32 = 1 << 3;
const MB_X2: u32 = 1 << 4;

struct Bindings {
    /// Virtual key -> pad button bit.
    buttons: Vec<(u8, u32)>,
    left_trigger_vk: u8,
    right_trigger_vk: u8,
    /// Presses LS and RS together (Focus / Special).
    focus_vk: u8,
    move_up: u8,
    move_down: u8,
    move_left: u8,
    move_right: u8,
}

fn parse_vk(name: &str) -> Option<u8> {
    let s = name.trim().to_ascii_uppercase();
    if s.len() == 1 {
        let b = s.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            return Some(b);
        }
    }
    match s.as_str() {
        "SPACE" => Some(0x20),
        "SHIFT" | "LSHIFT" => Some(0x10),
        "CTRL" | "LCTRL" | "CONTROL" => Some(0x11),
        "ALT" | "LALT" => Some(0x12),
        "TAB" => Some(0x09),
        "ENTER" | "RETURN" => Some(0x0D),
        "ESC" | "ESCAPE" => Some(0x1B),
        "BACKSPACE" | "BACK" => Some(0x08),
        "UP" => Some(0x26),
        "DOWN" => Some(0x28),
        "LEFT" => Some(0x25),
        "RIGHT" => Some(0x27),
        "CAPSLOCK" | "CAPS" => Some(0x14),
        // Mouse buttons, by their virtual keys.
        "MOUSE1" | "LMB" | "LEFTMOUSE" => Some(0x01),
        "MOUSE2" | "RMB" | "RIGHTMOUSE" => Some(0x02),
        "MOUSE3" | "MMB" | "MIDDLEMOUSE" => Some(0x04),
        "MOUSE4" | "XBUTTON1" => Some(0x05),
        "MOUSE5" | "XBUTTON2" => Some(0x06),
        _ => None,
    }
}

/// `controls.ini`'s `key = value` lines (keys lowercased; `;` and `#` start a comment).
fn parse_ini(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.split([';', '#']).next().unwrap_or("").split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect()
}

fn load_config() -> &'static Bindings {
    static CONFIG: OnceLock<Bindings> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let mut custom: HashMap<String, String> = HashMap::new();
        if let Ok(exe) = std::env::current_exe() {
            // `LARP_CONTROLS_INI` (the path the gamingwithhomie launcher templates set) first.
            let candidates = [
                std::env::var_os("LARP_CONTROLS_INI").map(std::path::PathBuf::from),
                exe.parent()
                    .and_then(|p| p.parent())
                    .map(|r| r.join("controls.ini")),
                exe.parent().map(|p| p.join("controls.ini")),
            ];
            for path in candidates.into_iter().flatten() {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    tracing::info!(path = %path.display(), "loaded custom controls.ini");
                    custom = parse_ini(&text);
                    break;
                }
            }
        }
        let env = |name: &str| {
            std::env::var(format!("LARP_{name}"))
                .or_else(|_| std::env::var(format!("DARNER_{name}")))
        };
        let truthy = |v: &str| v == "1" || v.eq_ignore_ascii_case("true");

        // controls.ini over the environment.
        let sens = custom
            .get("sensitivity")
            .cloned()
            .or_else(|| env("MOUSE_SENS").ok())
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.05)
            .unwrap_or(1.0);
        let invert_y = custom.get("invert_y").map_or_else(
            || env("MOUSE_INVERT_Y").is_ok_and(|v| v.trim() == "1"),
            |v| truthy(v),
        );
        let wheel_inv = custom.get("wheel_invert").map_or_else(
            || env("WHEEL_SCROLL_INVERT").is_ok_and(|v| v.trim() == "1"),
            |v| truthy(v),
        );
        SENS_BITS.store(sens.to_bits(), Ordering::Relaxed);
        INVERT_Y.store(invert_y, Ordering::Relaxed);
        WHEEL_INVERT.store(wheel_inv, Ordering::Relaxed);
        bindings(&custom)
    })
}

/// The bindings `controls.ini`'s lines `custom` give, over the defaults.
fn bindings(custom: &HashMap<String, String>) -> Bindings {
    let key_for = |name: &str, default: u8| -> u8 {
        custom
            .get(name)
            .and_then(|s| parse_vk(s))
            .unwrap_or(default)
    };

    // `melee` names the same button as `jump` (X).
    let jump = custom.get("jump").or_else(|| custom.get("melee")).and_then(|s| parse_vk(s)).unwrap_or(0x20);
    // PC GTA keybinds (beside mouse look and the triggers).
    let buttons = vec![
        (key_for("menu", 0x1B), MENU),                  // Escape -> Start/Pause
        (key_for("pause", b'P'), MENU),                 // P -> Pause
        (key_for("view", b'V'), VIEW),                  // V -> Camera / View
        (key_for("map", b'M'), MENU),                   // M -> Menu
        (key_for("sprint", 0x10), A),                   // Shift -> A (Sprint / Handbrake)
        (key_for("confirm", 0x0D), A),                  // Enter -> A
        (jump, X),                                      // Space -> X (Jump / Handbrake)
        (key_for("reload", b'R'), B),                   // R -> B (Reload / Back)
        (key_for("cancel", 0x08), B),                   // Backspace -> B
        (key_for("enter_vehicle", b'F'), Y),            // F -> Y (Enter/Exit vehicle)
        (key_for("interact", b'E'), RIGHT),             // E -> D-pad Right (Interact)
        (key_for("weapon_wheel", 0x09), LEFT_SHOULDER), // Tab -> LB (Weapon Wheel)
        (key_for("cover", b'Q'), RIGHT_SHOULDER),       // Q -> RB (Cover)
        (key_for("crouch", 0x11), LEFT_STICK),          // Ctrl -> L3 (Crouch/Stealth)
        (key_for("look_behind", b'C'), RIGHT_STICK),    // C -> R3 (Look Behind)
        (key_for("dpad_up", 0x26), UP),
        (key_for("dpad_down", 0x28), DOWN),
        (key_for("dpad_left", 0x25), LEFT),
        (key_for("dpad_right", 0x27), RIGHT),
        (b'1', UP),    // Phone / D-pad Up
        (b'2', DOWN),  // Character wheel / D-pad Down
        (b'3', LEFT),  // D-pad Left
        (b'4', RIGHT), // D-pad Right
    ];

    Bindings {
        buttons,
        left_trigger_vk: key_for("aim_key", b'Z'),
        right_trigger_vk: key_for("shoot_key", b'X'),
        focus_vk: key_for("focus", 0x14),
        move_up: key_for("move_up", b'W'),
        move_down: key_for("move_down", b'S'),
        move_left: key_for("move_left", b'A'),
        move_right: key_for("move_right", b'D'),
    }
}

/// The keys and mouse buttons `controls.ini` (or the defaults) bind to each pad
/// control, first choice first: what the key-cap prompts show
/// (`larp_game::prompts::use_bound_keys`, after gamingwithhomie/larp's `bound_keys`).
/// The right stick's directions are the mouse and are left out, so their prompts
/// keep the stick's picture.
pub(super) fn bound_keys() -> Vec<(larp_core::pad::PadControl, Vec<u8>)> {
    bound_keys_of(load_config())
}

fn bound_keys_of(cfg: &Bindings) -> Vec<(larp_core::pad::PadControl, Vec<u8>)> {
    use larp_core::pad::PadControl as C;
    let claimed = |vk: u8| cfg.buttons.iter().any(|&(k, _)| k == vk) || cfg.focus_vk == vk;
    // The keys bound to `bit`, then the mouse button that presses it while unbound.
    let keys = |bit: u32, mouse: Option<u8>| {
        let mut found: Vec<u8> = Vec::new();
        for &(vk, bound) in &cfg.buttons {
            if bound == bit && !found.contains(&vk) {
                found.push(vk);
            }
        }
        found.extend(mouse.filter(|&vk| !claimed(vk)));
        found
    };
    // A trigger: the mouse button that presses it while it is bound to a key, first.
    let trigger = |vk: u8, mouse: u8| if mouse_bit(vk).is_some() { vec![vk] } else { vec![mouse, vk] };
    vec![
        (C::Menu, keys(MENU, None)),
        (C::View, keys(VIEW, None)),
        (C::A, keys(A, None)),
        (C::B, keys(B, None)),
        (C::X, keys(X, None)),
        (C::Y, keys(Y, None)),
        (C::Up, keys(UP, None)),
        (C::Down, keys(DOWN, None)),
        (C::Left, keys(LEFT, None)),
        (C::Right, keys(RIGHT, None)),
        (C::LeftShoulder, keys(LEFT_SHOULDER, Some(0x05))),
        (C::RightShoulder, keys(RIGHT_SHOULDER, Some(0x06))),
        (C::LeftStick, keys(LEFT_STICK, None)),
        (C::RightStick, keys(RIGHT_STICK, Some(0x04))),
        (C::LeftTrigger, trigger(cfg.left_trigger_vk, 0x02)),
        (C::RightTrigger, trigger(cfg.right_trigger_vk, 0x01)),
        (C::LeftStickUp, vec![cfg.move_up]),
        (C::LeftStickDown, vec![cfg.move_down]),
        (C::LeftStickLeft, vec![cfg.move_left]),
        (C::LeftStickRight, vec![cfg.move_right]),
    ]
}

/// The mouse button bit of a virtual key, `None` for a keyboard key.
fn mouse_bit(vk: u8) -> Option<u32> {
    match vk {
        0x01 => Some(MB_LEFT),
        0x02 => Some(MB_RIGHT),
        0x04 => Some(MB_MIDDLE),
        0x05 => Some(MB_X1),
        0x06 => Some(MB_X2),
        _ => None,
    }
}

/// Whether `vk` is held: a mouse button from the buttons `mb`, else a key.
fn held(keys: &[KeyState], mb: u32, vk: u8) -> bool {
    match mouse_bit(vk) {
        Some(bit) => mb & bit != 0,
        None => keys.iter().any(|k| k.virtual_key == vk),
    }
}

/// The pad buttons and triggers the keys `keys` and mouse buttons `mb` press:
/// `(buttons, left trigger, right trigger)`. A mouse button bound in
/// `controls.ini` does only what it is bound to; MMB, Mouse4 and Mouse5 press
/// RS, LB and RB only while unbound, and RMB / LMB the triggers while those are
/// not bound to a mouse button.
fn pressed(cfg: &Bindings, keys: &[KeyState], mb: u32) -> (u32, f32, f32) {
    let mut buttons = cfg.buttons.iter().filter(|&&(vk, _)| held(keys, mb, vk)).fold(0u32, |all, &(_, bit)| all | bit);
    let claimed = |vk: u8| {
        cfg.buttons.iter().any(|&(k, _)| k == vk)
            || [cfg.focus_vk, cfg.left_trigger_vk, cfg.right_trigger_vk].contains(&vk)
    };
    for (vk, bit, button) in [(0x04, MB_MIDDLE, RIGHT_STICK), (0x05, MB_X1, LEFT_SHOULDER), (0x06, MB_X2, RIGHT_SHOULDER)] {
        if mb & bit != 0 && !claimed(vk) {
            buttons |= button;
        }
    }
    if held(keys, mb, cfg.focus_vk) {
        buttons |= LEFT_STICK | RIGHT_STICK;
    }
    let trigger = |vk: u8, hard: u32| {
        if held(keys, mb, vk) || (mouse_bit(vk).is_none() && mb & hard != 0) { 1.0 } else { 0.0 }
    };
    (buttons, trigger(cfg.left_trigger_vk, MB_RIGHT), trigger(cfg.right_trigger_vk, MB_LEFT))
}

pub(super) fn mouse_captured() -> bool {
    CAPTURED.load(Ordering::Relaxed)
}

/// Raw mouse input for `hwnd`, again each time the focus moves to another
/// of the process's windows (the title's, or the one the picture is shown in).
fn register_raw_mouse(hwnd: *mut c_void) {
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
    // SAFETY: a plain query.
    let foreground = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    if foreground != hwnd || RAW_WINDOW.swap(hwnd as usize, Ordering::Relaxed) == hwnd as usize {
        return;
    }
    let _ = load_config();
    // The mouse (generic desktop page, usage 2), its messages to `hwnd`.
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: 0,
        hwndTarget: hwnd,
    };
    // SAFETY: one device entry for a window of this process, on its thread.
    if unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
        tracing::warn!("mouse: RegisterRawInputDevices failed");
    } else {
        tracing::info!("mouse: Raw Input registered for KB+M camera control");
    }
}

fn set_capture(hwnd: *mut c_void, capture: bool) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ClipCursor, GetClientRect, ShowCursor};
    if CAPTURED.swap(capture, Ordering::Relaxed) == capture {
        return;
    }
    // SAFETY: plain Win32 calls on the window's thread, with locals.
    unsafe {
        if capture {
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetClientRect(hwnd, &mut rc) != 0 {
                let mut tl = POINT {
                    x: rc.left,
                    y: rc.top,
                };
                let mut br = POINT {
                    x: rc.right,
                    y: rc.bottom,
                };
                ClientToScreen(hwnd, &mut tl);
                ClientToScreen(hwnd, &mut br);
                let clip = RECT {
                    left: tl.x,
                    top: tl.y,
                    right: br.x,
                    bottom: br.y,
                };
                ClipCursor(&clip);
            }
            while ShowCursor(0) >= 0 {}
            tracing::debug!("mouse: captured for camera look");
        } else {
            ClipCursor(std::ptr::null());
            while ShowCursor(1) < 0 {}
            MOUSE_BUTTONS.store(0, Ordering::Relaxed);
            RAW_DX.store(0, Ordering::Relaxed);
            RAW_DY.store(0, Ordering::Relaxed);
            tracing::debug!("mouse: released");
        }
    }
}

/// A window message (through `mnk::window_message`, only while `bindings.ini`
/// is off): true when it was taken (the click that captures the cursor).
pub(super) fn handle_window_message(
    hwnd: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> bool {
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    if !mnk_enabled() || hwnd.is_null() {
        return false;
    }
    register_raw_mouse(hwnd);
    // A key or a mouse button hands control back to the keyboard and mouse (a pad takes it again
    // with its next press).
    if matches!(
        message,
        wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN | wm::WM_LBUTTONDOWN | wm::WM_RBUTTONDOWN | wm::WM_MBUTTONDOWN | wm::WM_XBUTTONDOWN
    ) && super::HOST_PAD_USED.swap(false, Ordering::Relaxed)
    {
        tracing::debug!("input: the keyboard and mouse are in use again");
    }
    let pad_used = super::HOST_PAD_USED.load(Ordering::Relaxed);
    // With a pad in the user's hands the mouse presses nothing: the cursor is theirs again.
    if pad_used && CAPTURED.load(Ordering::Relaxed) {
        set_capture(hwnd, false);
    }

    let x_bit = || match (wparam >> 16) as u16 {
        1 => MB_X1,
        2 => MB_X2,
        _ => 0,
    };
    match message {
        wm::WM_KILLFOCUS => set_capture(hwnd, false),
        wm::WM_ACTIVATE if (wparam & 0xFFFF) == 0 => set_capture(hwnd, false),
        wm::WM_LBUTTONDOWN => {
            if !CAPTURED.load(Ordering::Relaxed) && !pad_used {
                set_capture(hwnd, true);
                return true;
            }
            MOUSE_BUTTONS.fetch_or(MB_LEFT, Ordering::Relaxed);
        }
        wm::WM_LBUTTONUP => _ = MOUSE_BUTTONS.fetch_and(!MB_LEFT, Ordering::Relaxed),
        wm::WM_RBUTTONDOWN => _ = MOUSE_BUTTONS.fetch_or(MB_RIGHT, Ordering::Relaxed),
        wm::WM_RBUTTONUP => _ = MOUSE_BUTTONS.fetch_and(!MB_RIGHT, Ordering::Relaxed),
        wm::WM_MBUTTONDOWN => _ = MOUSE_BUTTONS.fetch_or(MB_MIDDLE, Ordering::Relaxed),
        wm::WM_MBUTTONUP => _ = MOUSE_BUTTONS.fetch_and(!MB_MIDDLE, Ordering::Relaxed),
        wm::WM_XBUTTONDOWN => _ = MOUSE_BUTTONS.fetch_or(x_bit(), Ordering::Relaxed),
        wm::WM_XBUTTONUP => _ = MOUSE_BUTTONS.fetch_and(!x_bit(), Ordering::Relaxed),
        wm::WM_MOUSEWHEEL if CAPTURED.load(Ordering::Relaxed) => {
            let delta = i32::from((wparam >> 16) as u16 as i16);
            let signed = if WHEEL_INVERT.load(Ordering::Relaxed) {
                -delta
            } else {
                delta
            };
            WHEEL_ACCUM.fetch_add(signed, Ordering::Relaxed);
        }
        // F10 (larp's settings menu) and F2 give the cursor back; a click takes it again.
        wm::WM_KEYDOWN if wparam == 0x79 || wparam == 0x71 => set_capture(hwnd, false),
        wm::WM_INPUT if CAPTURED.load(Ordering::Relaxed) => {
            let mut raw = std::mem::MaybeUninit::<RAWINPUT>::zeroed();
            let mut size = size_of::<RAWINPUT>() as u32;
            // SAFETY: a buffer of a whole RAWINPUT, its size given.
            let got = unsafe {
                GetRawInputData(
                    lparam as HRAWINPUT,
                    RID_INPUT,
                    raw.as_mut_ptr().cast(),
                    &mut size,
                    size_of::<RAWINPUTHEADER>() as u32,
                )
            };
            if got != u32::MAX {
                // SAFETY: zeroed, then filled by the system.
                let raw = unsafe { raw.assume_init() };
                if raw.header.dwType == RIM_TYPEMOUSE {
                    // SAFETY: a mouse's input.
                    let m = unsafe { &raw.data.mouse };
                    // Relative motion only.
                    if (m.usFlags & 1) == 0 {
                        RAW_DX.fetch_add(m.lLastX, Ordering::Relaxed);
                        RAW_DY.fetch_add(m.lLastY, Ordering::Relaxed);
                    }
                }
            }
        }
        _ => {}
    }
    false
}

/// The pad as the keyboard and mouse press it, when `LARP_CONTROLS=mnk` or the
/// mouse is captured (`fallback`).
pub(super) fn mnk_pad(keys: &[KeyState]) -> PadState {
    let cfg = load_config();
    let on = |vk: u8| -> f32 {
        if keys.iter().any(|k| k.virtual_key == vk) {
            1.0
        } else {
            0.0
        }
    };

    let mb = if CAPTURED.load(Ordering::Relaxed) {
        MOUSE_BUTTONS.load(Ordering::Relaxed)
    } else {
        0
    };
    let (mut buttons, left_trigger, right_trigger) = pressed(cfg, keys, mb);

    let wheel = WHEEL_ACCUM.swap(0, Ordering::Relaxed);
    if wheel > 0 {
        buttons |= LEFT;
    } else if wheel < 0 {
        buttons |= RIGHT;
    }

    let dx = RAW_DX.swap(0, Ordering::Relaxed) as f32;
    let dy = RAW_DY.swap(0, Ordering::Relaxed) as f32;
    let sens = f32::from_bits(SENS_BITS.load(Ordering::Relaxed)).max(0.05);
    // Raw mouse counts per poll to [-1, 1] stick deflection.
    let scale = 0.045 * sens;
    let mut rx = (dx * scale).clamp(-1.0, 1.0);
    let y_sign = if INVERT_Y.load(Ordering::Relaxed) {
        1.0
    } else {
        -1.0
    };
    let mut ry = (dy * scale * y_sign).clamp(-1.0, 1.0);

    // I/J/K/L as the right stick while the mouse is still.
    if rx == 0.0 {
        rx = on(b'L') - on(b'J');
    }
    if ry == 0.0 {
        ry = on(b'I') - on(b'K');
    }

    PadState {
        buttons,
        left_trigger,
        right_trigger,
        left_x: on(cfg.move_right) - on(cfg.move_left),
        left_y: on(cfg.move_up) - on(cfg.move_down),
        right_x: rx,
        right_y: ry,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(vk: u8) -> KeyState {
        KeyState { scan_code: 0, code_point: 0, virtual_key: vk, dead_key: false }
    }

    #[test]
    fn prompts_show_the_bound_keys() {
        use larp_core::pad::PadControl as C;
        let of = |b: &Bindings, c: C| bound_keys_of(b).into_iter().find(|(k, _)| *k == c).map(|(_, v)| v);
        let b = bindings(&HashMap::new());
        assert_eq!(of(&b, C::RightTrigger), Some(vec![0x01, b'X']));
        assert_eq!(of(&b, C::LeftShoulder), Some(vec![0x09, 0x05]));
        assert_eq!(of(&b, C::X), Some(vec![0x20]));
        let b = bindings(&parse_ini("melee = Mouse4
shoot_key = Mouse5
"));
        assert_eq!(of(&b, C::X), Some(vec![0x05]));
        assert_eq!(of(&b, C::LeftShoulder), Some(vec![0x09]));
        assert_eq!(of(&b, C::RightTrigger), Some(vec![0x06]));
    }

    #[test]
    fn mouse_buttons_bind_and_then_do_only_that() {
        // The defaults: as before.
        let b = bindings(&HashMap::new());
        assert_eq!(pressed(&b, &[], MB_X1), (LEFT_SHOULDER, 0.0, 0.0));
        assert_eq!(pressed(&b, &[], MB_LEFT | MB_RIGHT), (0, 1.0, 1.0));
        assert_eq!(pressed(&b, &[key(0x14)], 0).0, LEFT_STICK | RIGHT_STICK);
        // `melee = Mouse4`: Mouse4 presses X (melee), not LB.
        let b = bindings(&parse_ini("melee = Mouse4
"));
        assert_eq!(pressed(&b, &[], MB_X1).0, X);
        // `shoot_key = Mouse4`: Mouse4 is the right trigger, and LMB no longer is.
        let b = bindings(&parse_ini("shoot_key = Mouse4
"));
        assert_eq!(pressed(&b, &[], MB_X1), (0, 0.0, 1.0));
        assert_eq!(pressed(&b, &[], MB_LEFT), (0, 0.0, 0.0));
        // `focus = Mouse5`: both sticks, not RB.
        let b = bindings(&parse_ini("focus = Mouse5
"));
        assert_eq!(pressed(&b, &[], MB_X2).0, LEFT_STICK | RIGHT_STICK);
    }

    #[test]
    fn ini_lines_and_keys() {
        let ini = parse_ini("[x]\nSprint = Shift ; run\n# all comment\njump=space\nbad line\n");
        assert_eq!(ini.get("sprint").map(String::as_str), Some("Shift"));
        assert_eq!(ini.get("jump").and_then(|v| parse_vk(v)), Some(0x20));
        assert_eq!(ini.len(), 2);
        assert_eq!(parse_vk("f"), Some(b'F'));
        assert_eq!(parse_vk("Mouse1"), Some(0x01));
        assert_eq!(parse_vk("rmb"), Some(0x02));
        assert_eq!(parse_vk("Mouse5"), Some(0x06));
    }
}
