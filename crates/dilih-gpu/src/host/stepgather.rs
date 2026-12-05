//! `DILIH_STEP_GATHER=1` (off by default): a level of the steps done on the card
//! (`DILIH_CARD_STEPS`, [`super::card_steps`]) reads its places into the buffer between by one
//! dispatch for each host copy read, not by a `CopyBufferRegion` each.
//!
//! The fills done on the card read a few hundred bytes each, nearly all out of the one host copy
//! of the title's 174 MB heap: as many copy commands in our list, which the card runs one after
//! another whatever their size. With the switch the places read are written down as (offset in
//! the copy, offset in the buffer between, bytes) in upload memory of the list, in pieces of at
//! most [`PIECE`] bytes, and one dispatch of [`GATHER`] for each host copy copies them, a thread a
//! piece. The bytes that arrive are the same; a level with a read that is not whole dwords at a
//! dword's place (or more pieces than [`ENTRIES`] holds) is copied command by command, as before.
//!
//! Ported from OP-lite's `VICTORY_STEP_GATHER` (`crates/victory-gpu/src/host/card_steps.rs`),
//! itself from ProjectLeonida (mandy)'s `LEONIDA_STEP_GATHER`, whose technique is the masked pass
//! of felicienradio/cold-project-vi aff5fb2 (GPL-3.0-or-later). Not measured there (off).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{Host, compile, name};

/// Whether the reads of the steps on the card are gathered. Read once.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_STEP_GATHER"))
}

/// Copies pieces of a host copy into the buffer between: an entry is (offset in the copy, offset
/// between, bytes), all of whole dwords.
const GATHER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), SRV(t1), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer entries : register(t0);
ByteAddressBuffer source : register(t1);
RWByteAddressBuffer between : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint3 e = entries.Load3(at + id.x * 12u);
    [loop] for (uint i = 0u; i < e.z; i += 4u) {
        between.Store(e.y + i, source.Load(e.x + i));
    }
}
"#;

/// The most bytes an entry of [`GATHER`] copies: a thread's work.
pub(super) const PIECE: u64 = 256;

/// The bytes of a list's upload memory for entries, every level's behind the one before (12 bytes
/// an entry: 21,845 pieces, the 4 MiB buffer between in pieces of 192 bytes).
pub(super) const ENTRIES: u64 = 256 << 10;

pub(super) struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// [`GATHER`]'s root signature and pipeline, if it compiled.
pub(super) fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(GATHER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is inside it.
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
            name(&pso, || "dilih: pieces of host copies gathered for steps on the card".into());
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

/// What a level's reads are gathered with: the pass, the list's upload memory for entries (the
/// buffer, its mapping), and the bytes of it earlier levels took. Its own references, so the
/// helper of `DILIH_CARD_STEPS_ASIDE` can hold it.
pub(super) struct Gathering {
    pub(super) pass: &'static Pass,
    pub(super) entries: ID3D12Resource,
    pub(super) data: usize,
    pub(super) used: u64,
}

// SAFETY: D3D12 objects are free-threaded; the mapping is the list's own upload memory, written by
// whoever records the list (one thread at a time).
unsafe impl Send for Gathering {}

/// Since the last frame-rate line: dispatches of [`GATHER`], their entries, and levels that could
/// not be gathered (copied command by command).
static GATHERED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The entries of [`GATHER`] for a level's `reads` (the host copy read, by a number; the offset in
/// it; the offset in the buffer between; the bytes): for each host copy, in the order they first
/// come, its number, its first entry and how many, and the entries, a read's in pieces of
/// [`PIECE`] bytes at most. `None` if a read is not whole dwords at a dword's place in both
/// buffers, reaches past what 32 bits can say, or there are more than `room` entries.
pub(super) fn entries(reads: &[(usize, u64, u64, u64)], room: usize) -> Option<(Vec<(usize, u32, u32)>, Vec<[u32; 3]>)> {
    let mut sources: Vec<usize> = Vec::new();
    for &(source, ..) in reads {
        if !sources.contains(&source) {
            sources.push(source);
        }
    }
    let mut parts = Vec::with_capacity(sources.len());
    let mut entries: Vec<[u32; 3]> = Vec::with_capacity(reads.len());
    for &source in &sources {
        let from = entries.len();
        for &(_, offset, at, len) in reads.iter().filter(|r| r.0 == source) {
            if len == 0 || !offset.is_multiple_of(4) || !at.is_multiple_of(4) || !len.is_multiple_of(4) {
                return None;
            }
            u32::try_from(offset.checked_add(len)?).ok()?;
            u32::try_from(at.checked_add(len)?).ok()?;
            let mut done = 0;
            while done < len {
                let n = (len - done).min(PIECE);
                entries.push([(offset + done) as u32, (at + done) as u32, n as u32]);
                done += n;
            }
            if entries.len() > room {
                return None;
            }
        }
        parts.push((source, from as u32, (entries.len() - from) as u32));
    }
    Some((parts, entries))
}

/// Records `reads` (source, offset in it, offset between, bytes) into `between` by [`GATHER`], if
/// they can all be gathered: `between` must be in the unordered-access state, the sources in a
/// state shaders read (or common, promoted). `false` (nothing recorded) if they cannot.
///
/// # Safety
/// An open list; live buffers, the ranges inside them.
pub(super) unsafe fn record(
    g: &mut Gathering,
    list: &ID3D12GraphicsCommandList,
    between: &ID3D12Resource,
    reads: &[(&ID3D12Resource, u64, u64, u64)],
) -> bool {
    let numbered: Vec<(usize, u64, u64, u64)> = reads.iter().map(|&(b, o, a, l)| (b.as_raw() as usize, o, a, l)).collect();
    let room = (ENTRIES.saturating_sub(g.used) / 12) as usize;
    let Some((parts, entries)) = entries(&numbered, room) else {
        GATHERED[2].fetch_add(1, Ordering::Relaxed);
        return false;
    };
    // SAFETY: the caller's; the entries go into the list's own upload memory, behind those of
    // the levels before, where `entries` found room for them.
    unsafe {
        std::ptr::copy_nonoverlapping(entries.as_ptr().cast::<u8>(), (g.data + g.used as usize) as *mut u8, entries.len() * 12);
        list.SetComputeRootSignature(&g.pass.root);
        list.SetPipelineState(&g.pass.pso);
        list.SetComputeRootShaderResourceView(1, g.entries.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(3, between.GetGPUVirtualAddress());
        for &(number, from, count) in &parts {
            let Some(&(buffer, ..)) = reads.iter().find(|r| r.0.as_raw() as usize == number) else {
                continue;
            };
            list.SetComputeRootShaderResourceView(2, buffer.GetGPUVirtualAddress());
            let part = [g.used as u32 + from * 12, count];
            list.SetComputeRoot32BitConstants(0, 2, part.as_ptr().cast(), 0);
            list.Dispatch(count.div_ceil(64), 1, 1);
        }
    }
    g.used += entries.len() as u64 * 12;
    GATHERED[0].fetch_add(parts.len() as u64, Ordering::Relaxed);
    GATHERED[1].fetch_add(entries.len() as u64, Ordering::Relaxed);
    true
}

/// For the frame-rate line (with `DILIH_CARD_STEPS`).
pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let [passes, pieces, copied] = [0, 1, 2].map(|i| GATHERED[i].swap(0, Ordering::Relaxed) as f64 / frames.max(1.0));
    tracing::info!(
        "reads of the steps on the card gathered per frame (DILIH_STEP_GATHER=1): {passes:.2} dispatches for {pieces:.0} pieces, \
         {copied:.2} levels copied command by command"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A level's reads as entries: every byte of a read in one entry, in pieces, by host copy; a
    /// read that is not whole dwords, or more entries than there is room for, and there are none.
    #[test]
    fn reads_are_gathered_in_pieces_by_host_copy() {
        const A: usize = 0xa000;
        const B: usize = 0xb000;
        let reads = [(A, 0x9a8df00, 0, 480), (B, 64, 512, 80), (A, 0x98efd00, 768, 600), (A, 16, 1536, 4)];
        let (parts, entries) = entries(&reads, 64).unwrap();
        assert_eq!(parts, [(A, 0, 6), (B, 6, 1)]);
        assert_eq!(
            entries,
            [
                [0x9a8df00, 0, 256],
                [0x9a8df00 + 256, 256, 224],
                [0x98efd00, 768, 256],
                [0x98efd00 + 256, 768 + 256, 256],
                [0x98efd00 + 512, 768 + 512, 88],
                [16, 1536, 4],
                [64, 512, 80],
            ]
        );
        // Every read's bytes once, in order, source and place between alike.
        for (number, from, count) in parts {
            let mut covered: Vec<(u64, u64, u64)> = Vec::new();
            for e in &entries[from as usize..(from + count) as usize] {
                assert!(u64::from(e[2]) <= PIECE && e[2] % 4 == 0 && e[2] > 0);
                match covered.last_mut() {
                    Some(c) if c.0 + c.2 == u64::from(e[0]) && c.1 + c.2 == u64::from(e[1]) => c.2 += u64::from(e[2]),
                    _ => covered.push((u64::from(e[0]), u64::from(e[1]), u64::from(e[2]))),
                }
            }
            let asked: Vec<(u64, u64, u64)> = reads.iter().filter(|r| r.0 == number).map(|r| (r.1, r.2, r.3)).collect();
            assert_eq!(covered, asked);
        }
        // Exactly the room it needs, and one entry less.
        assert!(super::entries(&reads, 7).is_some());
        assert!(super::entries(&reads, 6).is_none());
        // Not whole dwords, not at a dword, nothing, past 32 bits.
        assert!(super::entries(&[(A, 0, 0, 7)], 64).is_none());
        assert!(super::entries(&[(A, 33, 0, 100)], 64).is_none());
        assert!(super::entries(&[(A, 32, 2, 100)], 64).is_none());
        assert!(super::entries(&[(A, 32, 0, 0)], 64).is_none());
        assert!(super::entries(&[(A, u64::from(u32::MAX) - 3, 0, 8)], 64).is_none());
        assert_eq!(super::entries(&[], 64), Some((Vec::new(), Vec::new())));
    }
}
