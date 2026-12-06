//! `LARP_COPY_SCATTER=1` (off by default): the fed graphics heap's copies
//! of a submission (`crate::heapfeed`, some 8,000 a frame of 4 KB each) go
//! up as one compute dispatch per upload buffer that reads a table of
//! (where to, where from, dwords), in place of a `CopyBufferRegion` call
//! each, whose driver cost (~0.45 us a call) was ~3 ms a frame on the
//! title's submitting thread. The copy queue is then a compute queue
//! (`crate::allocators`' copy lists with it), so its other copies run as
//! they did, in the same order, behind the same fence.
//!
//! The copies are first made apart ([`paint`]): each byte from the last copy
//! that writes it, as the copies in order would leave it, so one dispatch
//! may write them all at once. Pieces not on whole dwords go the old way
//! (they write no dword a dispatch writes).
//! A child module of `host`, split out of it to keep that file under the
//! asset policy's size limit.

#![allow(clippy::wildcard_imports)]

use super::*;

/// Whether `LARP_COPY_SCATTER=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_COPY_SCATTER").is_ok_and(|v| v == "1");
        if on {
            tracing::info!("LARP_COPY_SCATTER=1: the fed heap's copies go up as compute dispatches on a compute copy queue");
        }
        on
    })
}

/// Copies `spans` (`(at, len)`), applied in order, as pieces apart that
/// leave the same bytes: `(copy, at, len)`, each byte from the last copy
/// that writes it, sorted by `at`. Copies of no bytes give none.
pub(crate) fn paint(spans: &[(u64, u64)]) -> Vec<(usize, u64, u64)> {
    let end = |i: usize| spans[i].0 + spans[i].1;
    let mut order: Vec<usize> = (0..spans.len()).filter(|&i| spans[i].1 > 0).collect();
    order.sort_unstable_by_key(|&i| (spans[i].0, i));
    let mut out = Vec::with_capacity(order.len());
    let mut s = 0;
    while s < order.len() {
        let mut reach = end(order[s]);
        let mut e = s + 1;
        while e < order.len() && spans[order[e]].0 < reach {
            reach = reach.max(end(order[e]));
            e += 1;
        }
        if e - s == 1 {
            let i = order[s];
            out.push((i, spans[i].0, spans[i].1));
        } else {
            paint_cluster(&mut order[s..e], spans, &mut out);
        }
        s = e;
    }
    out
}

/// [`paint`] of copies that overlap one another: the latest first, each
/// giving what the later ones left of it.
fn paint_cluster(cluster: &mut [usize], spans: &[(u64, u64)], out: &mut Vec<(usize, u64, u64)>) {
    cluster.sort_unstable_by(|a, b| b.cmp(a));
    let first = out.len();
    // Bytes written by later copies: `[start, end)`, apart and not touching.
    let mut covered: std::collections::BTreeMap<u64, u64> = std::collections::BTreeMap::new();
    let mut over: Vec<(u64, u64)> = Vec::new();
    for &i in cluster.iter() {
        let (a, b) = (spans[i].0, spans[i].0 + spans[i].1);
        let lo = covered.range(..=a).next_back().filter(|(_, e)| **e > a).map_or(a, |(s, _)| *s);
        over.clear();
        over.extend(covered.range(lo..b).map(|(s, e)| (*s, *e)));
        let mut at = a;
        for &(s, e) in &over {
            if s > at {
                out.push((i, at, s - at));
            }
            at = at.max(e);
        }
        if at < b {
            out.push((i, at, b - at));
        }
        let (mut ns, mut ne) = (over.first().map_or(a, |o| o.0.min(a)), over.last().map_or(b, |o| o.1.max(b)));
        for (s, _) in &over {
            covered.remove(s);
        }
        if let Some((&s, &e)) = covered.range(..ns).next_back()
            && e == ns
        {
            covered.remove(&s);
            ns = s;
        }
        if let Some(e) = covered.remove(&ne) {
            ne = e;
        }
        covered.insert(ns, ne);
    }
    out[first..].sort_unstable_by_key(|p| p.1);
}

/// The dispatch's shader: a group of 64 threads per table entry of three
/// dwords (where to and where from in dwords, dwords).
const SCATTER: &str = r#"
cbuffer Span : register(b0) { uint first; };
StructuredBuffer<uint> table : register(t0);
StructuredBuffer<uint> from : register(t1);
RWStructuredBuffer<uint> to : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    uint e = (first + group.x) * 3u;
    uint d = table[e];
    uint s = table[e + 1u];
    uint n = table[e + 2u];
    [loop]
    for (uint i = t; i < n; i += 64u) {
        to[d + i] = from[s + i];
    }
}
"#;

struct Pipe {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

/// The pipeline, made at the first use; `None` (said once) if it could not be.
fn pipe(device: &ID3D12Device) -> Option<&'static Pipe> {
    static PIPE: OnceLock<Option<Pipe>> = OnceLock::new();
    PIPE.get_or_init(|| {
        let made = (|| -> windows::core::Result<Pipe> {
            let code = compile(SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1"))?;
            let root = root_signature_from_params(
                device,
                &[
                    root_param_constants(0, 1),
                    root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
                    root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
                    root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
                ],
            )?;
            // SAFETY: the code's own bytes; the root signature lives through the call.
            let pso = unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            }?;
            Ok(Pipe { root, pso })
        })();
        made.map_err(|e| tracing::warn!(error = %e, "LARP_COPY_SCATTER: no pipeline; the fed heap's copies go the old way")).ok()
    })
    .as_ref()
}

/// Table buffers (upload memory) with the submission that last read them:
/// one whose submission has finished is used again.
static TABLES: Mutex<Vec<(u64, ID3D12Resource, usize, u64)>> = Mutex::new(Vec::new());
const TABLE_BYTES: u64 = 1 << 20;

/// Since the last line: dispatches, pieces, bytes; copies the old way.
static COUNTS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The line of [`COUNTS`] per frame, with `LARP_SUBMIT_TIMES`.
pub(crate) fn line(frames: f64) {
    let c = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if on() {
        tracing::info!(
            "copy scatter a frame (LARP_COPY_SCATTER): {:.1} dispatches of {:.0} pieces ({:.2} MB)",
            c[0],
            c[1],
            c[2] / 1e6
        );
    }
}

impl Host {
    /// Whether the fed heap's copies into `to` can go as dispatches.
    pub(crate) fn scatter_usable(&self, to: &ID3D12Resource) -> bool {
        // SAFETY: a plain query of a live buffer.
        on() && unsafe { to.GetDesc() }.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
            && pipe(&self.device).is_some()
    }

    /// Ahead of submission `number`'s lists, on the copy queue behind the
    /// copies sent before: `pieces` (`(from, offset, at, len)`, apart, on
    /// whole dwords) into `to`. The caller keeps the upload buffers until
    /// `number` has finished, as for [`Host::copy_send`].
    pub(crate) fn scatter_send(&self, number: u64, to: &ID3D12Resource, pieces: &mut [(&ID3D12Resource, u64, u64, u64)]) {
        let Some(pipe) = pipe(&self.device) else { return };
        if pieces.is_empty() {
            return;
        }
        pieces.sort_by_key(|p| p.0.as_raw() as usize);
        let need = pieces.len() as u64 * 12;
        let finished = FINISHED.load(Ordering::Acquire);
        let kept = {
            let mut pool = TABLES.lock().unwrap_or_else(|e| e.into_inner());
            pool.iter().position(|t| t.0 <= finished && t.3 >= need).map(|i| pool.swap_remove(i))
        };
        let Some((_, table, data, cap)) =
            kept.or_else(|| self.upload_buffer(Pool::Upload, need.max(TABLE_BYTES)).map(|(b, d)| (0, b, d as usize, need.max(TABLE_BYTES))))
        else {
            fail(format_args!("LARP_COPY_SCATTER: no upload memory for a table"));
        };
        // SAFETY: mapped upload memory of `cap` >= `need` bytes, read by no
        // submission that has not finished.
        let words = unsafe { std::slice::from_raw_parts_mut(data as *mut u32, pieces.len() * 3) };
        for (w, p) in words.chunks_exact_mut(3).zip(pieces.iter()) {
            w.copy_from_slice(&[(p.2 / 4) as u32, (p.1 / 4) as u32, (p.3 / 4) as u32]);
        }
        let Some((lease, list)) = self.copy_list() else {
            fail(format_args!("no list for the copy queue"));
        };
        // SAFETY: an open list of ours on the copy (compute) queue; the
        // buffers live until `number` has finished (the caller's, the table here).
        let sent = unsafe {
            crate::submitzones::host(|| -> windows::core::Result<()> {
                // Behind the writes of what the queue ran before.
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
                list.SetComputeRootSignature(&pipe.root);
                list.SetPipelineState(&pipe.pso);
                list.SetComputeRootShaderResourceView(1, table.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(3, to.GetGPUVirtualAddress());
                let mut s = 0;
                while s < pieces.len() {
                    let from = pieces[s].0;
                    let e = s + pieces[s..].iter().take_while(|p| p.0.as_raw() == from.as_raw()).count();
                    list.SetComputeRootShaderResourceView(2, from.GetGPUVirtualAddress());
                    for first in (s..e).step_by(65_535) {
                        let groups = (e - first).min(65_535) as u32;
                        list.SetComputeRoot32BitConstants(0, 1, [first as u32].as_ptr().cast(), 0);
                        list.Dispatch(groups, 1, 1);
                        COUNTS[0].fetch_add(1, Ordering::Relaxed);
                    }
                    s = e;
                }
                list.Close()?;
                self.copy_queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                Ok(())
            })
        };
        if let Err(e) = sent {
            fail(format_args!("the fed heap's copies could not be sent as dispatches ({e})"));
        }
        keep_copy(number, (lease, list));
        TABLES.lock().unwrap_or_else(|e| e.into_inner()).push((number, table, data, cap));
        COUNTS[1].fetch_add(pieces.len() as u64, Ordering::Relaxed);
        COUNTS[2].fetch_add(pieces.iter().map(|p| p.3).sum::<u64>(), Ordering::Relaxed);
        COPY_COUNTS[COPY_LIST_COUNT].fetch_add(1, Ordering::Relaxed);
        COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::paint;

    /// The bytes copies leave, in order, against those [`paint`]'s pieces leave.
    fn check(spans: &[(u64, u64)]) {
        let size = spans.iter().map(|s| s.0 + s.1).max().unwrap_or(0) as usize;
        let mut want = vec![usize::MAX; size];
        for (i, &(at, len)) in spans.iter().enumerate() {
            want[at as usize..(at + len) as usize].fill(i);
        }
        let mut got = vec![usize::MAX; size];
        let pieces = paint(spans);
        for &(i, at, len) in &pieces {
            assert!(len > 0);
            assert!(got[at as usize..(at + len) as usize].iter().all(|&g| g == usize::MAX), "pieces overlap: {spans:?}");
            got[at as usize..(at + len) as usize].fill(i);
        }
        assert_eq!(got, want, "{spans:?}");
        assert!(pieces.windows(2).all(|w| w[0].1 + w[0].2 <= w[1].1), "sorted and apart");
    }

    #[test]
    fn apart_copies_stay_whole() {
        check(&[(0, 4), (8, 4), (4, 4)]);
        assert_eq!(paint(&[(8, 4), (0, 4)]), vec![(1, 0, 4), (0, 8, 4)]);
    }

    #[test]
    fn the_last_copy_wins() {
        check(&[(0, 16), (4, 4)]);
        check(&[(4, 4), (0, 16)]);
        check(&[(0, 8), (4, 8), (8, 8), (0, 4)]);
        check(&[(0, 0), (2, 0), (0, 3)]);
        assert_eq!(paint(&[(0, 16), (4, 4)]), vec![(0, 0, 4), (1, 4, 4), (0, 8, 8)]);
    }

    #[test]
    fn random_copies_leave_the_same_bytes() {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = |m: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % m
        };
        for _ in 0..2_000 {
            let n = 1 + next(40) as usize;
            let spans: Vec<(u64, u64)> = (0..n).map(|_| (next(200), next(48))).collect();
            check(&spans);
        }
    }
}
