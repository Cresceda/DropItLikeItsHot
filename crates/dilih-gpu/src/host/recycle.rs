//! A list's scratch buffers on the card, handed on to the next list instead of let go
//! (`DILIH_UAV_POOL`; on by default, `0`: each made when asked for and let go with its list,
//! as before).
//!
//! A list keeps a few buffers of its own on the card: the card's words of its indirect budget,
//! the clamped indirect arguments, the batched clamps' places; and for every recording that
//! copies shader-written bytes into a texture, the bytes between the copies. Each was made new
//! for a new list or recording: a committed buffer, waited for until resident and mapped
//! ([`resident`], [`mapped`]), a tenth of a millisecond with room on the card and up to
//! hundreds of milliseconds without, on the thread recording the list.
//!
//! Every one of them is written before it is read in each recording that uses it (a list
//! already uses its own from one recording to the next), and each starts a recording in the
//! common state (buffers fall back to it when a submission ends). So another list may as well
//! take it over. What a list gives back goes through [`retire`]: it is offered to the next
//! list only once every submission running when it was given back has finished, and the usual
//! lag after that. A buffer something else still holds is let go, not kept.
//!
//! Kept by exact width, none over [`LARGEST`], at most [`MOST`] bytes ([`MOST_LIMITED`] on a
//! PC with 32 GB or less). All of it is let go when the PC's commit runs short, when the card
//! passes [`CARD_FULL`] hundredths of its budget, or when no list asked for eight seconds.

use std::sync::atomic::AtomicU64;

use super::standby::Demand;
use super::*;

/// The most bytes kept.
const MOST: u64 = 128 << 20;

/// The same on a PC with little memory (`crate::residency::limited_host_ram`).
const MOST_LIMITED: u64 = 64 << 20;

/// The widest buffer kept.
const LARGEST: u64 = 16 << 20;

/// Past this share of the card's budget (hundredths) nothing is kept.
const CARD_FULL: u64 = 95;

/// The width of a list's card words of its indirect budget (`HostList::make_card_budget`).
pub(super) const CARD_BUDGET_BYTES: u64 = 256;

/// Buffers no list holds now.
static POOL: Mutex<Spare<ID3D12Resource>> = Mutex::new(Spare::new());

/// Asks of the pool, by second ([`sweep`] rolls it).
static DEMAND: Mutex<Demand> = Mutex::new(Demand::new());

/// Since the start: taken from the pool, made because it had none; kept now, their bytes;
/// bytes let go by trims.
static STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Whether lists hand their scratch buffers on.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_UAV_POOL").is_none_or(|v| v != "0"))
}

/// [`STATS`], for the line of `standby::say`.
pub(super) fn stats() -> [u64; 5] {
    std::array::from_fn(|k| STATS[k].load(Ordering::Relaxed))
}

/// A scratch buffer on the card of exactly `size` bytes, in the common state, its contents
/// whatever the last list left: one handed on, else a new one ([`Host::uav_buffer`]).
pub(super) fn take(host: &Host, size: u64) -> Option<ID3D12Resource> {
    if on() && size <= LARGEST {
        DEMAND.lock().unwrap_or_else(|e| e.into_inner()).ask();
        let kept = POOL.lock().unwrap_or_else(|e| e.into_inner()).take(size);
        if let Some(buffer) = kept {
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[2].fetch_sub(1, Ordering::Relaxed);
            STATS[3].fetch_sub(size, Ordering::Relaxed);
            return Some(buffer);
        }
    }
    STATS[1].fetch_add(1, Ordering::Relaxed);
    // (`DILIH_PLACED_BUFFERS`) Each is written before it is read in every recording (above).
    let (state, flags) = (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    crate::placed::place(&host.device, crate::placed::Kind::Card, size, state, flags).or_else(|| host.uav_buffer(size))
}

/// A list is done with `buffers` (each with its width, as [`take`] was asked): kept for the
/// next list once nothing running can still use them; without the pool, let go now.
pub(super) fn give_back(buffers: Vec<(ID3D12Resource, u64)>) {
    if buffers.is_empty() || !on() {
        return;
    }
    retire(Returning(buffers));
}

/// Buffers on their way back to the pool: they enter it when this is dropped, which
/// [`retire`] does once the submissions that may use them have finished.
struct Returning(Vec<(ID3D12Resource, u64)>);

impl Drop for Returning {
    fn drop(&mut self) {
        keep(std::mem::take(&mut self.0));
    }
}

fn keep(buffers: Vec<(ID3D12Resource, u64)>) {
    let most = if crate::residency::limited_host_ram() { MOST_LIMITED } else { MOST };
    let mut freed = Vec::new();
    {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        for (buffer, size) in buffers {
            // (Held elsewhere too, by a slot or a list: not ours to hand on.)
            if size > LARGEST || references(&buffer) > 1 {
                freed.push(buffer);
                continue;
            }
            match pool.give(buffer, size, most) {
                None => {
                    STATS[2].fetch_add(1, Ordering::Relaxed);
                    STATS[3].fetch_add(size, Ordering::Relaxed);
                }
                Some(buffer) => freed.push(buffer),
            }
        }
    }
    // Let go outside the lock.
    drop(freed);
}

/// Once a second (the host's sweep): a new window of asking, and everything let go if no list
/// asked for eight seconds, the PC's commit runs short or the card is nearly full.
pub(super) fn sweep() {
    let quiet = {
        let mut demand = DEMAND.lock().unwrap_or_else(|e| e.into_inner());
        demand.roll();
        demand.peak() == 0
    };
    let card_full = host()
        .and_then(|h| h.video_memory())
        .is_some_and(|[budget, used, ..]| budget > 0 && used >= budget / 100 * CARD_FULL);
    if quiet || card_full || crate::residency::critical_commit() {
        trim();
    }
}

/// Lets go of every kept buffer.
fn trim() {
    let gone: Vec<(ID3D12Resource, u64)> = {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.kept.is_empty() {
            return;
        }
        pool.bytes = 0;
        std::mem::take(&mut pool.kept)
    };
    let bytes: u64 = gone.iter().map(|(_, size)| *size).sum();
    STATS[2].fetch_sub(gone.len() as u64, Ordering::Relaxed);
    STATS[3].fetch_sub(bytes, Ordering::Relaxed);
    STATS[4].fetch_add(bytes, Ordering::Relaxed);
    drop(gone);
}
