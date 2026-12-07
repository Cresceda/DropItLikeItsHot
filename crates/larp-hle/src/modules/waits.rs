//! The title's `Sleep`, passed to the host with the call's place in the
//! title noted for the frame's waits (`larp_gpu::framewaits`): its
//! polls sleep where its render thread ends a frame and where one of its
//! pools has run out, and only the place tells those apart.
#![allow(non_snake_case)]

use crate::{HleModule, hle_export, runtime};

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from(ms: u32, caller: usize) {
    // An offset past the image's end is a caller above the title, and
    // reads as one.
    let place = runtime::main_image().and_then(|base| caller.checked_sub(base)).unwrap_or(0);
    larp_gpu::framewaits::title_sleep(place, ms, || match poll_wait(ms, poll_us()) {
        // A high-resolution timer's wait (the standard library's on Windows).
        Some(short) => std::thread::sleep(short),
        // SAFETY: plain wait.
        None => unsafe { windows_sys::Win32::System::Threading::Sleep(ms) },
    });
}

/// `LARP_SLEEP_POLL=<microseconds>` (off: 0 or unset; 50 to 2000): the
/// title's `Sleep(1)` and `Sleep(2)`, the passes of its polls of a word
/// another thread or the card sets, wait this long instead, so a poller on
/// the frame's path sees the word sooner (more passes, on spare cores).
fn poll_us() -> u32 {
    static US: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *US.get_or_init(|| {
        let us = std::env::var("LARP_SLEEP_POLL").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        let us = if us == 0 { 0 } else { us.clamp(50, 2000) };
        if us != 0 {
            tracing::info!(us, "the title's Sleep(1) and Sleep(2) wait this many microseconds (LARP_SLEEP_POLL)");
        }
        us
    })
}

/// The wait in place of `Sleep(ms)` with [`poll_us`] at `us`: none (the
/// call as asked) but for 1 and 2 ms with the switch on.
fn poll_wait(ms: u32, us: u32) -> Option<std::time::Duration> {
    (us != 0 && (1..=2).contains(&ms)).then(|| std::time::Duration::from_micros(u64::from(us)))
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "waits",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports: vec![hle_export!(Sleep)],
    }
}

#[cfg(test)]
mod tests {
    use super::poll_wait;
    use std::time::Duration;

    #[test]
    fn only_short_sleeps_with_the_switch_on() {
        assert_eq!(poll_wait(2, 0), None);
        assert_eq!(poll_wait(0, 250), None);
        assert_eq!(poll_wait(1, 250), Some(Duration::from_micros(250)));
        assert_eq!(poll_wait(2, 250), Some(Duration::from_micros(250)));
        assert_eq!(poll_wait(14, 250), None);
    }
}
