//! RAM trims after skornuta's victory-memory-stack (`0013`, `0023`), as HotScarlett 4ba8fff39
//! (HotDaduska) took them in.
//!
//! - `DILIH_ALLOCATOR_RENEW_S=<s>` (live; unset or 0: off): a D3D12 command allocator never gives
//!   back the memory of the most its list ever recorded into it, so a list that once took a
//!   loading frame's commands keeps that for the run (HotScarlett: 1,600 host lists and preludes
//!   held about 2.3 GB of private memory). With the switch a host list's reset (the only moment
//!   its allocator holds nothing that runs) takes a new allocator once the one it has is `s`
//!   seconds old (5 at least); the old one goes after the list is reset. `DILIH_LIST_POOL_IDLE_S`
//!   only lets go of idle lists, and lists are rarely idle.
//! - `DILIH_BUDGET_PACK=1` (live for lists made from then on): a host list's indirect-work budget
//!   in mapped memory (256 bytes, `HostList::budget`) was a buffer of its own, which takes 64 KiB;
//!   with the switch it is a 256-byte slot of a shared 64 KiB buffer, zeroed when taken, given
//!   back behind the submissions running when its list goes ([`retire`]). HotScarlett's known
//!   issue: car lights at night turning brighter, then off, after a while (suspected).

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use super::*;

/// Read at each host list's reset.
static RENEW_S: crate::live::Switch = crate::live::Switch::new("DILIH_ALLOCATOR_RENEW_S", renew_s);

/// Read when a host list first needs its budget.
static PACK: crate::live::Switch = crate::live::Switch::new("DILIH_BUDGET_PACK", crate::live::one);

/// The seconds; 0 off. At least 5, at most an hour.
fn renew_s(text: Option<&str>) -> u64 {
    match crate::live::number(text) {
        0 => 0,
        s => s.clamp(5, 3600),
    }
}

/// Since the start: allocators renewed, renewals that failed to make one.
static RENEWED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the start: the change of the process's private bytes over the drops of old allocators
/// (other threads allocate meanwhile: a sum over many drops, near what they gave back).
static FREED: AtomicI64 = AtomicI64::new(0);

/// A host list's allocator and when it was made.
pub(super) type Allocator = Mutex<(ID3D12CommandAllocator, Instant)>;

pub(super) fn allocator(made: ID3D12CommandAllocator) -> Allocator {
    Mutex::new((made, Instant::now()))
}

/// At a host list's reset, with every submission of it finished: a new allocator in `slot` if
/// the one there is old enough; the old one, to let go ([`let_go`]) once the list is reset with
/// the new one (which needs no reset of its own).
pub(super) fn renew(
    slot: &mut (ID3D12CommandAllocator, Instant),
) -> Option<ID3D12CommandAllocator> {
    let secs = RENEW_S.get();
    if secs == 0 || slot.1.elapsed().as_secs() < secs {
        return None;
    }
    // SAFETY: plain object creation.
    let made: windows::core::Result<ID3D12CommandAllocator> = unsafe {
        host()?
            .device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
    };
    match made {
        Ok(fresh) => Some(std::mem::replace(slot, (fresh, Instant::now())).0),
        Err(_) => {
            // The old one serves on, and is asked about again later.
            slot.1 = Instant::now();
            RENEWED[1].fetch_add(1, Relaxed);
            None
        }
    }
}

/// Drops an old allocator [`renew`] gave (nothing of it runs) and counts what that gave back.
pub(super) fn let_go(old: ID3D12CommandAllocator) {
    let before = crate::memline::process_memory().1;
    drop(old);
    let after = crate::memline::process_memory().1;
    FREED.fetch_add(before as i64 - after as i64, Relaxed);
    RENEWED[0].fetch_add(1, Relaxed);
}

const SLOT: u64 = 256;
const SLAB: u64 = 64 << 10;

/// The budgets' shared buffers (buffer, mapping), and the free slots (buffer, offset).
type Slabs = (Vec<(ID3D12Resource, usize)>, Vec<(usize, u64)>);
static SLABS: Mutex<Slabs> = Mutex::new((Vec::new(), Vec::new()));

/// Since the start: budgets given a slot of a shared buffer.
static PACKED: AtomicU64 = AtomicU64::new(0);

/// A host list's indirect-work budget in mapped memory: its buffer, the budget's offset in it
/// and its mapped address; for a slot of a shared buffer, what gives it back.
pub(crate) struct Budget {
    pub(super) buffer: ID3D12Resource,
    pub(super) offset: u64,
    pub(super) data: usize,
    _slot: Option<Slot>,
}

/// A slot of [`SLABS`]: given back when its list goes, behind the submissions running then.
struct Slot(usize, u64);

/// Gives the slot back once the submissions running at its list's end ran.
struct Free(usize, u64);

impl Drop for Free {
    fn drop(&mut self) {
        SLABS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .push((self.0, self.1));
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        retire(Free(self.0, self.1));
    }
}

impl Budget {
    pub(super) fn new(host: &Host) -> Option<Budget> {
        if !PACK.on() {
            let (buffer, data) = host.shared_buffer(SLOT)?;
            return Some(Budget {
                buffer,
                offset: 0,
                data: data as usize,
                _slot: None,
            });
        }
        let mut slabs = SLABS.lock().unwrap_or_else(|e| e.into_inner());
        if slabs.1.is_empty() {
            let (buffer, data) = host.shared_buffer(SLAB)?;
            name(&buffer, || "indirect budgets".into());
            let at = slabs.0.len();
            slabs.0.push((buffer, data as usize));
            // Taken from the front: the buffer's first slot first.
            slabs
                .1
                .extend((0..SLAB / SLOT).rev().map(|k| (at, k * SLOT)));
        }
        let (slab, offset) = slabs.1.pop()?;
        let (buffer, data) = &slabs.0[slab];
        let data = data + offset as usize;
        // A slot given back holds its last list's words: zeroed, as a new buffer is.
        // SAFETY: the slot's 256 mapped bytes, ours alone now (its last list's submissions ran).
        unsafe { std::ptr::write_bytes(data as *mut u8, 0, SLOT as usize) };
        PACKED.fetch_add(1, Relaxed);
        Some(Budget {
            buffer: buffer.clone(),
            offset,
            data,
            _slot: Some(Slot(slab, offset)),
        })
    }
}

/// For the frame lines; nothing while both are off and unused.
pub(super) fn line() {
    let (slabs, free) = {
        let s = SLABS.lock().unwrap_or_else(|e| e.into_inner());
        (s.0.len() as u64, s.1.len() as u64)
    };
    let renewed = [RENEWED[0].load(Relaxed), RENEWED[1].load(Relaxed)];
    if let Some(text) = line_text(
        RENEW_S.get(),
        PACK.get(),
        renewed,
        FREED.load(Relaxed),
        PACKED.load(Relaxed),
        slabs,
        free,
    ) {
        tracing::info!("{text}");
    }
}

fn line_text(
    secs: u64,
    pack: u64,
    renewed: [u64; 2],
    freed: i64,
    packed: u64,
    slabs: u64,
    free: u64,
) -> Option<String> {
    if secs == 0 && pack == 0 && renewed == [0, 0] && packed == 0 {
        return None;
    }
    let held = slabs * (SLAB / SLOT) - free;
    Some(format!(
        "RAM trims since the start: host list allocators renewed {} (DILIH_ALLOCATOR_RENEW_S={secs}: live, 0 off), \
         {} not made, about {:.0} MB freed by dropping the old ones; indirect budgets packed {packed} \
         (DILIH_BUDGET_PACK={pack}), {held} held now in {slabs} shared 64 KiB buffers (alone: {:.0} MB)",
        renewed[0],
        renewed[1],
        freed as f64 / f64::from(1 << 20),
        (held * SLAB) as f64 / f64::from(1 << 20),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_renew_switch_reads_seconds() {
        assert_eq!(renew_s(None), 0);
        assert_eq!(renew_s(Some("0")), 0);
        assert_eq!(renew_s(Some("1")), 5);
        assert_eq!(renew_s(Some(" 30")), 30);
        assert_eq!(renew_s(Some("100000")), 3600);
        assert_eq!(renew_s(Some("x")), 0);
    }

    #[test]
    fn the_line_is_left_out_when_off_and_unused() {
        assert_eq!(line_text(0, 0, [0, 0], 0, 0, 0, 0), None);
        let text = line_text(30, 1, [40, 1], 300 << 20, 600, 3, 168).unwrap();
        assert!(text.contains("renewed 40 (DILIH_ALLOCATOR_RENEW_S=30: live, 0 off), 1 not made, about 300 MB freed"), "{text}");
        assert!(text.ends_with("packed 600 (DILIH_BUDGET_PACK=1), 600 held now in 3 shared 64 KiB buffers (alone: 38 MB)"), "{text}");
    }
}
