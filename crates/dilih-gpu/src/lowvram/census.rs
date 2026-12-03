//! The VRAM census for testers' logs (#70): ray tracing fell to 2-3 fps on
//! testers' PCs, and their logs did not say where the card's memory went.
//!
//! Every [`EVERY_MS`] (from the host's sweep, once a second) one line at
//! info (`dilih_gpu::lowvram::census`): both of the system's memory groups
//! for this process (the card's own, and the PC's memory shared with the
//! card, where the driver pages what does not fit), the low-VRAM profile
//! and its tier, the ray tracing asked for, the native-RT structures (all,
//! the BLASes alive, the BLAS budget, evicted), the texture pools (card
//! blocks, page heaps, parked and staging blocks in the PC's memory) and
//! the card copies of title buffers. The first line also names the card
//! and its driver.
//!
//! While the card's use is past its budget, a warning (so "Warnings only"
//! logs have it too) at once and then every [`HINT_EVERY_MS`]: by how much,
//! the biggest holder the layer knows, and what to try ([`likely_cause`]).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use super::{Mode, Tier};

const MB: u64 = 1 << 20;
/// Milliseconds between two census lines.
pub(crate) const EVERY_MS: u64 = 10_000;
/// Milliseconds between two hints while the card stays over its budget.
pub(crate) const HINT_EVERY_MS: u64 = 60_000;

/// What holds the card's memory as far as the layer counts it (bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Holders {
    /// Native-RT structures alive (BLAS and TLAS buffers).
    pub(crate) rt: u64,
    /// Texture blocks and page heaps on the card.
    pub(crate) textures: u64,
    /// Card copies of title buffers and windows.
    pub(crate) copies: u64,
}

/// What the hint knows of the run besides the figures.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Setup<'a> {
    /// The ray tracing asked for (`super::ray_tracing_asked`), `None`: off.
    pub(crate) rt: Option<&'a str>,
    pub(crate) tier: Tier,
    pub(crate) mode: Mode,
    /// Frame generation asked for (DLSS or FSR 3; 1.5-2 GB of the card).
    pub(crate) framegen: bool,
}

/// The likely cause of the card being past its budget: `None` while `used`
/// is within `budget`. `shared_used` is what the PC's memory shared with
/// the card holds for this process.
pub(crate) fn likely_cause(budget: u64, used: u64, shared_used: u64, h: Holders, s: Setup) -> Option<String> {
    if budget == 0 || used <= budget {
        return None;
    }
    let rest = used.saturating_sub(h.rt + h.textures + h.copies);
    let holders = [
        (h.rt, "ray-tracing structures"),
        (h.textures, "texture pools"),
        (h.copies, "card copies of title buffers"),
        (rest, "the title's own resources and render targets (the rest)"),
    ];
    // 0 structures, 1 textures, 2 copies, 3 the rest.
    let (which, (biggest, name)) =
        holders.iter().copied().enumerate().max_by_key(|&(_, (bytes, _))| bytes).unwrap_or((3, (rest, holders[3].1)));
    let mut tries: Vec<&str> = Vec::new();
    if s.mode == Mode::Off {
        tries.push("remove DILIH_LOW_VRAM=0 from Further switches (it turns the low-VRAM profile off)");
    }
    // (a card already tight or minimal has nothing looser to gain from "tight")
    let looser = s.tier.level() < Tier::Tight.level();
    if s.rt.is_some() {
        if looser {
            tries.push("DILIH_LOW_VRAM=tight in Further switches (smaller ray-tracing structures and texture pools)");
        }
        tries.push(if s.tier == Tier::Minimal {
            "RTX Off in the launcher: a 6 GB card has no room for ray tracing"
        } else {
            "RTX Off in the launcher if it still falls"
        });
    }
    if which == 1 {
        if s.rt.is_none() && looser {
            tries.push("DILIH_LOW_VRAM=tight in Further switches");
        }
        tries.push("Texture loading: Detail on demand");
    }
    if s.framegen {
        tries.push("Frame Generation off (it takes 1.5-2 GB of the card)");
    }
    if which == 3 {
        tries.push("the 1080p resolution or DLSS Performance (smaller render targets)");
    }
    tries.push("close other programs that use the card (browsers, overlays, recorders)");
    let rt = s.rt.map_or_else(|| "ray tracing off".to_owned(), |rt| format!("{rt} on"));
    Some(format!(
        "likely cause: the card's memory is {} MB past its budget ({} of {} MB) and the driver pages the rest to the PC's memory \
         ({} MB of it in use), read over the bus: frame rates fall to a few fps. Biggest holder: {name}, {} MB (ray-tracing \
         structures {} MB, texture pools {} MB, card copies of title buffers {} MB, the rest {} MB); {rt}, low-VRAM profile {} \
         (DILIH_LOW_VRAM={}). Try: {}",
        (used - budget) / MB,
        used / MB,
        budget / MB,
        shared_used / MB,
        biggest / MB,
        h.rt / MB,
        h.textures / MB,
        h.copies / MB,
        rest / MB,
        s.tier.name(),
        s.mode.name(),
        tries.join("; "),
    ))
}

/// Whether `every` ms passed since `last` (0: never), taking the turn if so.
fn due(last: &AtomicU64, now: u64, every: u64) -> bool {
    let then = last.load(Relaxed);
    (then == 0 || now >= then + every) && last.compare_exchange(then, now.max(1), Relaxed, Relaxed).is_ok()
}

static LAST_LINE: AtomicU64 = AtomicU64::new(0);
static LAST_HINT: AtomicU64 = AtomicU64::new(0);
static NAMED: AtomicBool = AtomicBool::new(false);

/// Whether frame generation is asked for.
fn framegen_asked() -> bool {
    ["DILIH_FRAMEGEN", "DILIH_FSR_FRAMEGEN"].iter().any(|name| std::env::var_os(name).is_some_and(|v| v == "1"))
}

/// Once a second, from the host's sweep: `memory` is `Host::video_memory`
/// (budget and use of the card's own memory, then of the PC's shared).
pub(crate) fn tick(memory: Option<[u64; 4]>) {
    let Some([budget, used, shared_budget, shared_used]) = memory else { return };
    let now = crate::host::now_ms();
    let over = budget > 0 && used > budget;
    if !over {
        // The next time over is said at once.
        LAST_HINT.store(0, Relaxed);
    }
    let line = now >= EVERY_MS && due(&LAST_LINE, now, EVERY_MS);
    let hint = over && due(&LAST_HINT, now, HINT_EVERY_MS);
    if !line && !hint {
        return;
    }
    let profile = super::profile();
    let rt_figures = crate::hwrt::memory_figures();
    let [blocks, heaps, parked, staging] = crate::pool::census();
    let holders = Holders {
        rt: rt_figures.map_or(0, |f| f[0]),
        textures: blocks + heaps,
        copies: crate::shadow::live_span_bytes(),
    };
    let setup = Setup { rt: super::ray_tracing_asked(), tier: profile.caps.tier, mode: profile.mode, framegen: framegen_asked() };
    if line {
        if !NAMED.swap(true, Relaxed)
            && let Some(card) = crate::host::host().and_then(|h| h.card())
        {
            tracing::info!(
                "VRAM census of {} (vendor {:#06x}, {} MB of its own memory, driver {}): a line every {} s, a warning while past the budget",
                card.name,
                card.vendor,
                card.own / MB,
                crate::host::driver_text(card.driver),
                EVERY_MS / 1000
            );
        }
        let rt = match rt_figures {
            Some([all, blas, blas_budget, evicted]) => format!(
                "native RT structures {} MB (BLASes alive {} MB of a budget of {} MB, {evicted} evicted since the start)",
                all / MB,
                blas / MB,
                blas_budget / MB
            ),
            None => match setup.rt {
                Some(rt) => format!("{rt} (its structures not counted here)"),
                None => "ray tracing off".to_owned(),
            },
        };
        tracing::info!(
            "VRAM census: the card's own memory: budget {} MB, in use {} MB ({} %); the PC's memory shared with the card: budget {} MB, \
             in use {} MB; low-VRAM profile {} (DILIH_LOW_VRAM={}); {rt}; textures: card blocks {} MB, page heaps {} MB, parked in \
             the PC's memory {} MB, staging blocks {} MB (PC); card copies of title buffers {} MB; the rest {} MB; past the budget: {}",
            budget / MB,
            used / MB,
            (used * 100).checked_div(budget).unwrap_or(0),
            shared_budget / MB,
            shared_used / MB,
            profile.caps.tier.name(),
            profile.mode.name(),
            blocks / MB,
            heaps / MB,
            parked / MB,
            staging / MB,
            holders.copies / MB,
            used.saturating_sub(holders.rt + holders.textures + holders.copies) / MB,
            match super::evict::level() {
                0 if over => "yes (DILIH_VRAM_EVICT=0: no reaction)".to_owned(),
                0 => "no".to_owned(),
                step => format!("yes, step {step} of {}", super::evict::DEEPEST),
            },
        );
    }
    if hint && let Some(text) = likely_cause(budget, used, shared_used, holders, setup) {
        tracing::warn!("VRAM {text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn setup(rt: Option<&'static str>, tier: Tier) -> Setup<'static> {
        Setup { rt, tier, mode: Mode::Auto, framegen: false }
    }

    #[test]
    fn no_hint_within_the_budget() {
        let h = Holders { rt: GB, textures: 2 * GB, copies: 0 };
        assert_eq!(likely_cause(7 * GB, 7 * GB, 3 * GB, h, setup(Some("native"), Tier::Tight)), None);
        assert_eq!(likely_cause(0, 9 * GB, 0, h, setup(None, Tier::Normal)), None, "no budget known");
    }

    #[test]
    fn ray_tracing_past_the_budget_names_its_structures_and_the_way_out() {
        // An 8 GB card (budget about 7,300 MB) with native RT: structures 3 GB, the biggest.
        let h = Holders { rt: 3 * GB, textures: 2 * GB, copies: GB / 2 };
        let text = likely_cause(7_300 * MB, 8_000 * MB, 3 * GB, h, setup(Some("native ray tracing (DILIH_RT_NATIVE)"), Tier::Low)).unwrap();
        assert!(text.contains("700 MB past its budget (8000 of 7300 MB)"), "{text}");
        assert!(text.contains("Biggest holder: ray-tracing structures, 3072 MB"), "{text}");
        assert!(text.contains("DILIH_LOW_VRAM=tight"), "{text}");
        assert!(text.contains("RTX Off"), "{text}");
        assert!(text.contains("the rest 2368 MB"), "{text}");
        // Already tight: no tight advice, RTX Off stays.
        let text = likely_cause(7_300 * MB, 8_000 * MB, 0, h, setup(Some("native"), Tier::Tight)).unwrap();
        assert!(!text.contains("DILIH_LOW_VRAM=tight"), "{text}");
        assert!(text.contains("RTX Off"), "{text}");
        // A 6 GB card (minimal): tight would be looser, and ray tracing has no room at all.
        let text = likely_cause(5_600 * MB, 6_100 * MB, 0, h, setup(Some("native"), Tier::Minimal)).unwrap();
        assert!(!text.contains("DILIH_LOW_VRAM=tight"), "{text}");
        assert!(text.contains("a 6 GB card has no room for ray tracing"), "{text}");
        assert!(text.contains("low-VRAM profile minimal"), "{text}");
        let textures = Holders { rt: 0, textures: 4 * GB, copies: GB / 2 };
        let text = likely_cause(5_600 * MB, 6_100 * MB, 0, textures, setup(None, Tier::Minimal)).unwrap();
        assert!(!text.contains("DILIH_LOW_VRAM=tight") && text.contains("Detail on demand"), "{text}");
    }

    #[test]
    fn the_biggest_holder_picks_the_advice() {
        let textures = Holders { rt: 0, textures: 5 * GB, copies: GB };
        let text = likely_cause(7 * GB, 8 * GB, 0, textures, setup(None, Tier::Normal)).unwrap();
        assert!(text.contains("Biggest holder: texture pools"), "{text}");
        assert!(text.contains("Detail on demand"), "{text}");
        assert!(!text.contains("RTX Off"), "{text}");
        let rest = Holders { rt: 0, textures: GB, copies: 0 };
        let s = Setup { framegen: true, ..setup(None, Tier::Normal) };
        let text = likely_cause(7 * GB, 8 * GB, 0, rest, s).unwrap();
        assert!(text.contains("Biggest holder: the title's own resources"), "{text}");
        assert!(text.contains("Frame Generation off"), "{text}");
        assert!(text.contains("1080p"), "{text}");
    }

    #[test]
    fn the_profile_turned_off_is_said_first() {
        let s = Setup { mode: Mode::Off, ..setup(Some("native"), Tier::Normal) };
        let text = likely_cause(7 * GB, 8 * GB, 0, Holders::default(), s).unwrap();
        assert!(text.contains("Try: remove DILIH_LOW_VRAM=0"), "{text}");
        assert!(text.contains("(DILIH_LOW_VRAM=0)"), "{text}");
    }

    #[test]
    fn turns_come_every_so_often() {
        let last = AtomicU64::new(0);
        assert!(due(&last, 500, 10_000), "the first is at once");
        assert!(!due(&last, 9_000, 10_000));
        assert!(due(&last, 10_500, 10_000));
        assert!(!due(&last, 10_600, 10_000));
    }
}
