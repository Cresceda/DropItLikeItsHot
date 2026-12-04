use super::*;

#[test]
fn the_switch_reads_off_follow_or_a_floor() {
    assert_eq!(read(None), 0);
    assert_eq!(read(Some("0")), 0);
    assert_eq!(read(Some(" off ")), 0);
    assert_eq!(read(Some("")), 0);
    assert_eq!(read(Some("1")), FOLLOW);
    assert_eq!(read(Some("follow")), FOLLOW);
    assert_eq!(read(Some("100")), FOLLOW);
    assert_eq!(read(Some("8192")), 8192);
    assert_eq!(read(Some("lots")), 0);
}

#[test]
fn the_most_is_a_share_of_the_pcs_ram() {
    let ram = 32u64 << 30;
    assert_eq!(most_mb(None, ram), 16384);
    assert_eq!(most_mb(Some("80"), ram), 26112);
    assert_eq!(most_mb(Some("95"), ram), 26112, "held to 80 %");
    assert_eq!(most_mb(Some("5"), ram), 3072, "held to 10 %");
    assert_eq!(most_mb(Some("x"), 16u64 << 30), 8192);
}

#[test]
fn following_rounds_down_never_falls_and_stops_at_the_most() {
    assert_eq!(wanted(0, 17000, 9000, 16384), 0);
    assert_eq!(wanted(FOLLOW, 9000, 0, 16384), 8960);
    assert_eq!(wanted(FOLLOW, 9000, 12800, 16384), 12800, "never down while on");
    assert_eq!(wanted(FOLLOW, 18035, 12800, 16384), 16384);
    assert_eq!(wanted(8192, 18035, 0, 16384), 8192);
    assert_eq!(wanted(30000, 18035, 0, 16384), 16384);
}

/// Limits that refuse floors above `most` MB and note every call.
struct Fake {
    most: u64,
    calls: Vec<Option<u64>>,
}

impl Limits for Fake {
    fn floor(&mut self, mb: u64, _max: usize) -> Result<(), u32> {
        self.calls.push(Some(mb));
        if mb > self.most { Err(1450) } else { Ok(()) }
    }
    fn off(&mut self, _original: (usize, usize, u32), _max: usize) -> Result<(), u32> {
        self.calls.push(None);
        Ok(())
    }
}

#[test]
fn a_floor_is_set_once_a_second_lowered_when_refused_and_taken_off() {
    let t0 = Instant::now();
    let at = |s: f64| t0 + Duration::from_secs_f64(s);
    let mut s = State::new((200 << 10, 1380 << 10, 0), 32 << 30, t0);
    let mut f = Fake { most: 6000, calls: Vec::new() };
    // Off and nothing given: no call at all.
    s.steer(0, at(0.0), &mut f);
    assert!(f.calls.is_empty());
    // Refused at 8192 and 7168 and 6144, given at 5120.
    s.steer(8192, at(0.0), &mut f);
    assert_eq!(f.calls, [Some(8192), Some(7168), Some(6144), Some(5120)]);
    assert_eq!((s.given_mb, s.sets, s.refused, s.last_error), (5120, 1, 3, 1450));
    // A higher floor waits 30 s after the refusal.
    s.steer(8448, at(2.0), &mut f);
    assert_eq!(f.calls.len(), 4);
    // Then it is asked again: refused, and not lower than what is held.
    f.most = 5300;
    s.steer(8448, at(31.0), &mut f);
    assert_eq!(&f.calls[4..], [Some(8448), Some(7424), Some(6400), Some(5376)]);
    assert_eq!(s.given_mb, 5120);
    // A change at most once a second, then off.
    s.steer(0, at(31.5), &mut f);
    assert_eq!(s.given_mb, 5120);
    s.steer(0, at(32.5), &mut f);
    assert_eq!(f.calls.last(), Some(&None));
    assert_eq!(s.given_mb, 0);
}

#[test]
fn counts_go_to_the_time_with_or_without_a_floor() {
    let t0 = Instant::now();
    let mut s = State::new((0, 0, 0), 32 << 30, t0);
    let mut pc = [0u32; 32];
    // Counters near the u32 wrap, to see it does not matter.
    pc[crate::framelog::PC_TRANSITION] = u32::MAX - 500;
    let mut ws = 18_000 * MB;
    let mut faults = 0;
    for i in 0..=200u64 {
        // 0.1 s frames: the first 10 s without a floor (1,000 transition
        // faults and 10 MB fallen a second), the next 10 s with one (200 a
        // second, nothing fallen).
        if i == 101 {
            s.given_mb = 12800;
        }
        let on = s.given_mb > 0;
        if i > 0 {
            pc[crate::framelog::PC_TRANSITION] = pc[crate::framelog::PC_TRANSITION].wrapping_add(if on { 20 } else { 100 });
            pc[crate::framelog::PC_PAGE_READS] += if on { 1 } else { 5 };
            if !on {
                ws -= MB;
            }
            faults += 150;
        }
        s.count(t0 + Duration::from_millis(100 * i), Reading { ws, faults, pc });
    }
    let [off, on] = s.kinds;
    assert!((off.secs - 10.0).abs() < 1e-6 && (on.secs - 10.0).abs() < 1e-6, "{off:?} {on:?}");
    assert_eq!((off.transition, off.hard, off.fell), (10_000, 500, 100 * MB));
    assert_eq!((on.transition, on.hard, on.fell), (2_000, 100, 0));
    let (t, h, mb) = kept(&s.kinds);
    assert!((t - 8000.0).abs() < 1e-6 && (h - 400.0).abs() < 1e-6 && (mb - 100.0).abs() < 1e-6, "{t} {h} {mb}");
    assert_eq!(s.window.frames, 201);
    assert_eq!((s.window.low, s.window.high), (17_900 * MB, 18_000 * MB));
    assert_eq!(s.window.faults, 30_000);
    let line = text(&s, FOLLOW, 16384, 20.0, ws, 900);
    assert!(line.starts_with("working-set floor (DILIH_WS_FLOOR=1: following the working set, at most 16384 MB): floor 12800 MB, hard;"), "{line}");
    assert!(line.contains("fell 100 MB between frames"), "{line}");
    assert!(line.contains("12000 transition faults"), "{line}");
    assert!(line.contains("with a floor (10 s): 200 transition, 10.0 hard, 0.0 MB fallen; without (10 s): 1000 transition, 50.0 hard, 10.0 MB fallen"), "{line}");
    assert!(line.ends_with("estimate): 8000 transition faults, 400 hard, 100 MB"), "{line}");
}

#[test]
fn nothing_is_said_kept_until_both_kinds_have_run() {
    let kinds = [Kind { secs: 30.0, transition: 3000, hard: 0, fell: 0 }, Kind { secs: 4.0, transition: 0, hard: 0, fell: 0 }];
    assert_eq!(kept(&kinds), (0.0, 0.0, 0.0));
}

#[cfg(windows)]
#[test]
fn windows_takes_the_floor_and_gives_the_limits_back() {
    use windows_sys::Win32::System::Memory::{QUOTA_LIMITS_HARDWS_MIN_DISABLE, QUOTA_LIMITS_HARDWS_MIN_ENABLE};
    let original = sys::limits();
    let max = 1usize << 30;
    let mut p = sys::Process;
    p.floor(256, max).expect("a floor of 256 MB");
    let (min, got_max, flags) = sys::limits();
    assert_eq!(min, 256 << 20);
    assert!(got_max >= max);
    assert_ne!(flags & QUOTA_LIMITS_HARDWS_MIN_ENABLE, 0, "{flags:#x}");
    p.off(original, max).expect("the limits back");
    let (min, _, flags) = sys::limits();
    assert_eq!(min, original.0);
    assert_ne!(flags & QUOTA_LIMITS_HARDWS_MIN_DISABLE, 0, "{flags:#x}");
}
