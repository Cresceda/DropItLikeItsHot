//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`DILIH_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `DILIH_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.

use super::*;
use crate::shadow::Shadow;

pub(super) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
pub(super) fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at.is_multiple_of(4) && len.is_multiple_of(4)
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`DILIH_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("DILIH_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is
        // inside it.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            name(&pso, || "dilih: changed words sent to the card".into());
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
    /// When it was last given back ([`now_ms`], ms).
    given: u64,
}

/// (memory audit item 2) Send memory alive and its bytes (spare or
/// held by a submission).
static ALIVE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

impl Drop for Memory {
    fn drop(&mut self) {
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        ALIVE[1].fetch_sub(self.size, Ordering::Relaxed);
    }
}

/// For the holders line: send buffers alive and their bytes, of them
/// spare and their bytes, the spare's oldest idle time (ms), and the most
/// kept spare ([`kept`]).
pub(crate) fn meter() -> [u64; 6] {
    let spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();
    let oldest = spare.iter().map(|m| now.saturating_sub(m.given)).max().unwrap_or(0);
    [
        ALIVE[0].load(Ordering::Relaxed),
        ALIVE[1].load(Ordering::Relaxed),
        spare.len() as u64,
        spare.iter().map(|m| m.size).sum(),
        oldest,
        kept(),
    ]
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

impl Memory {
    pub(super) fn bytes(&self) -> u64 {
        self.size
    }
}

/// (`DILIH_SPARE_IDLE_S`, [`spareidle`]) Takes out of the spares those `which` names, given
/// each one's bytes and the ms since it was given back.
pub(super) fn take_idle(which: impl FnOnce(&[(u64, u64)]) -> Vec<usize>) -> Vec<Memory> {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();
    let seen: Vec<(u64, u64)> = spare.iter().map(|m| (m.size, now.saturating_sub(m.given))).collect();
    let mut go = which(&seen);
    go.sort_unstable_by(|a, b| b.cmp(a));
    go.into_iter().map(|i| spare.remove(i)).collect()
}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// At most this much is kept.
///
/// (memory audit item 2) `DILIH_SEND_SPARE_MB=<n>`: at most n MiB
/// kept. A/B candidate on a 32 GB PC: 128 (a submission sends 73-93 MB a
/// frame at most, run card-3: what is kept covers one; a bigger send makes
/// its buffer anew, an upload buffer of 8-128 MiB).
fn kept() -> u64 {
    static MOST: OnceLock<Option<u64>> = OnceLock::new();
    let most = *MOST.get_or_init(|| {
        let mb = std::env::var("DILIH_SEND_SPARE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        if let Some(mb) = mb {
            tracing::info!(mb, "send buffers: at most {mb} MiB kept spare (DILIH_SEND_SPARE_MB)");
        }
        mb.map(|mb| mb << 20)
    });
    // (#167) Unset: 256 MB on a PC of 32 GB or less (`crate::memplan`).
    most.unwrap_or_else(|| crate::memplan::send_spare(768 << 20, crate::memplan::ram_aware()))
}

/// The first submission that sends makes one buffer of n MiB (at most 512) and puts it with
/// the spares, so that sends of up to that much later find memory instead of making an upload
/// buffer on the submitting thread then. The first send happens while the title boots.
fn send_warm() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| {
        let mb = std::env::var("DILIH_SEND_WARM_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0).min(512);
        if mb > 0 {
            tracing::info!(mb, "send buffers: one of {mb} MiB made at the first send (DILIH_SEND_WARM_MB)");
        }
        mb
    }) << 20
}

/// Makes the [`send_warm`] buffer once.
fn warm(host: &Host) {
    static DONE: std::sync::Once = std::sync::Once::new();
    let size = send_warm();
    if size == 0 {
        return;
    }
    DONE.call_once(|| {
        if let Some(m) = made(host, size) {
            SPARE.lock().unwrap_or_else(|e| e.into_inner()).push(m);
        }
    });
}

fn memory(host: &Host, size: u64) -> Option<Memory> {
    warm(host);
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            return Some(spare.swap_remove(i));
        }
    }
    let made_size = made_size(size);
    let memory = made(host, made_size);
    if memory.is_none() {
        // (The caller sends from the copies' CPU sides instead, as with `DILIH_SEND_OWN=0`.)
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 4 || n.is_power_of_two() {
            tracing::warn!(bytes = size, made = made_size, times = n, "send buffer: none made; this submission sends from the copies' CPU sides");
        }
    }
    memory
}

/// The size of a send buffer made for `size` bytes ([`crate::growth::stepped`]). Up to
/// 16 MiB by doubles (8 MiB at least), so that the next send of about this size finds it:
/// what submissions send differs from frame to frame. Above it, to whole 16 MiB steps: by
/// doubles a send of 2.1 GiB asked for a 4 GiB upload buffer, nearly twice what it needs,
/// which the PC may not have.
fn made_size(size: u64) -> u64 {
    crate::growth::stepped(size, 8 << 20)
}

/// A send buffer of `size` bytes, made now, in upload memory. (Card memory the CPU maps,
/// `DILIH_SEND_BAR=1`, was removed on 2026-12-03: it saved the card 5 of 5.4 ms of copies in
/// a captured frame, but filling it took the submitting thread 8-9 ms a frame instead of 3,
/// 73-93 MB, runs card-3 against card-1: stores through the bus cost more.)
fn made(host: &Host, size: u64) -> Option<Memory> {
    // (`DILIH_PLACED_BUFFERS`) Sends copy only bytes written into them; spares are reused anyway.
    let (buffer, data) = crate::placed::upload(host, size)?;
    vidbook::kind(&buffer, vidbook::Kind::Send);
    name(&buffer, || "bytes a submission sends up".into());
    ALIVE[0].fetch_add(1, Ordering::Relaxed);
    ALIVE[1].fetch_add(size, Ordering::Relaxed);
    Some(Memory {
        buffer,
        data: data as usize,
        size,
        given: 0,
    })
}

/// (`DILIH_CPU_SIDE_PLAIN`) [`memory`] for sends out of plain CPU sides, which the card
/// cannot copy from: never none. Upload memory first, then memory shared with the card, then
/// card memory the CPU maps; then the same again every 5 ms (other sends come back as their
/// submissions finish, the system's pressure passes) for two seconds; then the process stops,
/// said: a send left out would leave a card side stale, and its shaders would read old bytes.
fn memory_for_plain(host: &Host, size: u64) -> Memory {
    if let Some(m) = memory(host, size) {
        return m;
    }
    let started = std::time::Instant::now();
    loop {
        let size = made_size(size);
        let other = host.shared_buffer(size).or_else(|| host.mapped_card_buffer(size, false));
        if let Some((buffer, data)) = other {
            vidbook::kind(&buffer, vidbook::Kind::Send);
            name(&buffer, || "bytes a submission sends up (a plain CPU side's)".into());
            ALIVE[0].fetch_add(1, Ordering::Relaxed);
            ALIVE[1].fetch_add(size, Ordering::Relaxed);
            tracing::warn!(bytes = size, "send buffer: no upload memory; sending a plain CPU side's bytes from another kind");
            return Memory { buffer, data: data as usize, size, given: 0 };
        }
        if started.elapsed() > std::time::Duration::from_secs(2) {
            fail(format_args!(
                "no memory of any kind for {size} bytes a submission sends up from plain CPU sides (DILIH_CPU_SIDE_PLAIN) in 2 s"
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        if let Some(m) = memory(host, size) {
            return m;
        }
    }
}

/// The submission has run.
pub(super) fn give_back(mut memory: Memory) {
    memory.given = now_ms();
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    while spare.iter().map(|m| m.size).sum::<u64>() > kept() {
        spare.remove(0);
    }
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)]) -> Option<Own> {
    let began = std::time::Instant::now();
    // (`DILIH_CPU_SIDE_PLAIN`) Plain CPU sides have no buffer the card could copy from: their
    // bytes go through memory of the submission's own, or not at all.
    let plain = dirty.iter().any(|(shadow, _)| shadow.card_sides().is_some_and(|(cpu, ..)| cpu.is_none()));
    if pass(host).is_none() {
        if plain {
            fail(format_args!("the send pass is missing and plain CPU sides (DILIH_CPU_SIDE_PLAIN) have nothing else to send by"));
        }
        return None;
    }
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let short = |&(a, b): &(usize, usize)| short(a, b - a);
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    for (_, ranges) in dirty {
        let mut runs = Vec::new();
        for &(a, b) in ranges.iter().filter(|r| !short(r)) {
            runs.push((a, at, b - a));
            at += ((b - a) as u64).next_multiple_of(16);
        }
        let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
        copies.push(Copy { runs, pairs: (at, words as u32) });
        at += (words as u64 * 8).next_multiple_of(16);
    }
    if at == 0 {
        return None;
    }
    let memory = if plain { memory_for_plain(host, at) } else { memory(host, at)? };
    let mut moves: Vec<(usize, usize, usize)> = Vec::new();
    let mut work: Vec<(usize, &[(usize, usize)], usize)> = Vec::new();
    for ((shadow, ranges), copy) in dirty.iter().zip(&copies) {
        let from = shadow.card_data() as usize;
        moves.extend(copy.runs.iter().map(|&(a, to, n)| (from + a, memory.data + to as usize, n)));
        // (80,000 runs of some words a frame: in pieces of work.)
        let mut to = memory.data + copy.pairs.0 as usize;
        for ranges in ranges.chunks(RUNS_AT_A_TIME) {
            let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
            if words > 0 {
                work.push((from, ranges, to));
                to += words * 8;
            }
        }
    }
    let one = |i: usize| {
        let (from, ranges, to) = work[i];
        let mut to = to as *mut [u32; 2];
        for &(a, b) in ranges.iter().filter(|r| short(r)) {
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's mapping (its CPU side, which
                // the thread that asked, and waits, alone writes in these
                // ranges) and inside the memory, which has room for every
                // pair, a piece of work's behind the last one's.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    crate::land::each_under(work.len(), &one);
    STATS[0].fetch_add(moves.iter().map(|m| m.2 as u64).sum(), Ordering::Relaxed);
    STATS[1].fetch_add(moves.len() as u64, Ordering::Relaxed);
    STATS[2].fetch_add(copies.iter().map(|c| u64::from(c.pairs.1)).sum(), Ordering::Relaxed);
    crate::shadow::copy_all(moves);
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some(Own { memory, copies })
}

impl Own {
    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before"
    /// (`hashed`, as the record reads it) are left readable by compute shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)],
        looked: impl Fn(&Shadow) -> bool,
        hashed: impl Fn(&Shadow) -> bool,
    ) {
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for ((shadow, _), copy) in dirty.iter().zip(&self.copies) {
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, &self.memory.buffer, from, n as u64) };
            }
            let mut state = (looked(shadow) || !copy.runs.is_empty()).then_some(dest);
            if copy.pairs.1 > 0 {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            if let Some(was) = state
                && hashed(shadow)
                && (!copy.runs.is_empty() || copy.pairs.1 > 0)
            {
                last.push(transition(&shadow.buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                list.ResourceBarrier(&first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, self.memory.buffer.GetGPUVirtualAddress());
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer.GetGPUVirtualAddress());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                list.ResourceBarrier(&last);
            }
        }
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.memory
    }
}

#[cfg(test)]
mod tests {
    use super::made_size;

    /// (`DILIH_CPU_SIDE_PLAIN`) A copy whose CPU side is plain memory sends what changed in it
    /// to its card side, byte for byte, by pairs and by copies, and nothing else.
    #[test]
    fn a_plain_cpu_side_sends_what_changed_to_the_card_side() {
        let Some(host) = super::host() else {
            return; // no host GPU
        };
        const LEN: u64 = 1 << 17;
        let card = host.uav_buffer(LEN).expect("a card side");
        let (shadow, data) = crate::shadow::plain_card_copy_for_tests(card.clone(), LEN).expect("plain memory");
        assert!(shadow.card_sides().is_some_and(|(cpu, ..)| cpu.is_none()), "the CPU side is no buffer");
        // SAFETY: the plain side's bytes, written here alone.
        let cpu = unsafe { std::slice::from_raw_parts_mut(data, LEN as usize) };
        for (i, b) in cpu.iter_mut().enumerate() {
            *b = (i * 7 + (i >> 9)) as u8 | 1;
        }
        // Whole words (pairs of one dispatch), a long run (a copy) and odd bytes (a copy).
        let ranges = vec![(256, 512), (4096, 70_000), (100_001, 100_007)];
        let dirty = vec![(shadow.clone(), ranges.clone())];
        let own = super::take(host, &dirty).expect("sent through memory of the submission's own");
        let list = host.new_list().unwrap();
        // SAFETY: an open list of ours; live buffers.
        unsafe { own.record(host, &list.list, &dirty, |_| false, |s| s.card_sides().is_some_and(|(_, before, _)| before.is_some())) };
        list.close();
        host.execute(&[&list]);
        let (out, out_data) = host.shared_buffer(LEN).unwrap();
        let back = host.new_list().unwrap();
        // SAFETY: an open list; live buffers of LEN bytes.
        unsafe { back.list.CopyBufferRegion(&out, 0, &card, 0, LEN) };
        back.close();
        host.execute(&[&back]);
        // SAFETY: the mapping, LEN bytes; the card is done.
        let got = unsafe { std::slice::from_raw_parts(out_data, LEN as usize) };
        for (i, (&got, &want)) in got.iter().zip(cpu.iter()).enumerate() {
            let sent = ranges.iter().any(|&(a, b)| (a..b).contains(&i));
            assert_eq!(got, if sent { want } else { 0 }, "byte {i}");
        }
    }

    #[test]
    fn send_buffers_double_up_to_16_mib_then_grow_by_16_mib_steps() {
        const MIB: u64 = 1 << 20;
        assert_eq!(made_size(1), 8 * MIB);
        assert_eq!(made_size(8 * MIB + 1), 16 * MIB);
        assert_eq!(made_size(16 * MIB), 16 * MIB);
        assert_eq!(made_size(16 * MIB + 1), 32 * MIB);
        assert_eq!(made_size(100 * MIB), 112 * MIB);
        // (By doubles this was 4 GiB.)
        assert_eq!(made_size(2150 * MIB), 2160 * MIB);
        for size in [1, 5 * MIB, 17 * MIB, 999 * MIB + 3] {
            assert!(made_size(size) >= size);
        }
    }
}
