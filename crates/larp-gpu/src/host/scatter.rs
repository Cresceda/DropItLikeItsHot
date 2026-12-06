//! `LARP_COPY_SCATTER=1` (off by default): the fed graphics heap's copies
//! of a submission (`crate::heapfeed`, some 8,000 a frame of 4 KB each) go
//! up as one compute dispatch per upload buffer that reads a table of
//! (where to, where from, dwords), in place of a `CopyBufferRegion` call
//! each, whose driver cost (~0.45 us a call) was ~3 ms a frame on the
//! title's submitting thread. `=1`: the copy queue is then a compute queue
//! (`crate::allocators`' copy lists with it), so its other copies run as
//! they did, in the same order, behind the same fence. `=2`: the copy queue
//! stays a copy queue; the dispatches go to a compute queue of their own,
//! behind what the copy queue was sent, and the copy queue waits for them.
//!
//! The copies are first made apart ([`paint`]): each byte from the last copy
//! that writes it, as the copies in order would leave it, so one dispatch
//! may write them all at once. Pieces not on whole dwords go the old way
//! (they write no dword a dispatch writes).
//! A child module of `host`, split out of it to keep that file under the
//! asset policy's size limit.

#![allow(clippy::wildcard_imports)]

use super::*;

/// `LARP_COPY_SCATTER`: 0 (off), 1 or 2.
fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("LARP_COPY_SCATTER").as_deref() {
            Ok("1") => 1,
            Ok("2") => 2,
            _ => 0,
        };
        if mode != 0 {
            tracing::info!(mode, "LARP_COPY_SCATTER: the fed heap's copies go up as compute dispatches (1: on a compute copy queue, 2: on a compute queue of their own)");
        }
        mode
    })
}

/// Whether the fed heap's copies go as dispatches.
pub(crate) fn on() -> bool {
    mode() != 0
}

/// Whether a piece of `len` bytes goes as a dispatch: `LARP_COPY_SCATTER_MAX`
/// bytes at most (default: any), larger ones by the copy engine.
pub(crate) fn takes(len: u64) -> bool {
    static MAX: OnceLock<u64> = OnceLock::new();
    len <= *MAX.get_or_init(|| std::env::var("LARP_COPY_SCATTER_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(u64::MAX))
}

/// Whether the copy queue is a compute queue (`LARP_COPY_SCATTER=1`).
pub(crate) fn compute_copy_queue() -> bool {
    mode() == 1
}

/// Copies `spans` (`(at, len)`), applied in order, as pieces apart that
/// leave the same bytes: `(copy, at, len)`, each byte from the last copy
/// that writes it, sorted by `at`. Copies of no bytes give none.
pub(crate) fn paint(spans: &[(u64, u64)]) -> Vec<(usize, u64, u64)> {
    // (start, end, copy), sorted by where they go.
    let mut items: Vec<(u64, u64, usize)> =
        spans.iter().enumerate().filter(|(_, s)| s.1 > 0).map(|(i, s)| (s.0, s.0 + s.1, i)).collect();
    items.sort_unstable();
    let mut out = Vec::with_capacity(items.len());
    let mut covered: Vec<(u64, u64)> = Vec::new();
    let mut s = 0;
    while s < items.len() {
        let mut reach = items[s].1;
        let mut e = s + 1;
        while e < items.len() && items[e].0 < reach {
            reach = reach.max(items[e].1);
            e += 1;
        }
        if e - s == 1 {
            out.push((items[s].2, items[s].0, items[s].1 - items[s].0));
        } else {
            paint_cluster(&mut items[s..e], &mut covered, &mut out);
        }
        s = e;
    }
    out
}

/// [`paint`] of copies that overlap one another: the latest first, each
/// giving what the later ones left of it. `covered`: room for the bytes
/// later copies write, `[start, end)` sorted and apart.
/// shortcut: a cluster of k copies costs O(k^2) moves in `covered`; the
/// heap's sends have clusters of a few, upgrade to a tree if one grows large.
fn paint_cluster(cluster: &mut [(u64, u64, usize)], covered: &mut Vec<(u64, u64)>, out: &mut Vec<(usize, u64, u64)>) {
    cluster.sort_unstable_by_key(|x| std::cmp::Reverse(x.2));
    let first = out.len();
    covered.clear();
    for &(a, b, i) in cluster.iter() {
        let lo = covered.partition_point(|c| c.1 <= a);
        let mut hi = lo;
        let mut at = a;
        while hi < covered.len() && covered[hi].0 < b {
            let (s, e) = covered[hi];
            if s > at {
                out.push((i, at, s - at));
            }
            at = at.max(e);
            hi += 1;
        }
        if at < b {
            out.push((i, at, b - at));
        }
        let joined = if lo < hi { (covered[lo].0.min(a), covered[hi - 1].1.max(b)) } else { (a, b) };
        covered.splice(lo..hi, [joined]);
    }
    out[first..].sort_unstable_by_key(|p| p.1);
}

/// The dispatch's shader: a group of 64 threads per table entry (at most
/// [`CHUNK`] bytes) of three dwords (where to and where from in dwords,
/// dwords), by 16 bytes where all three allow.
const SCATTER: &str = r#"
cbuffer Span : register(b0) { uint first; };
StructuredBuffer<uint> table : register(t0);
StructuredBuffer<uint> from : register(t1);
StructuredBuffer<uint4> from4 : register(t2);
RWStructuredBuffer<uint> to : register(u0);
RWStructuredBuffer<uint4> to4 : register(u1);
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    uint e = (first + group.x) * 3u;
    uint d = table[e];
    uint s = table[e + 1u];
    uint n = table[e + 2u];
    if (((d | s | n) & 3u) == 0u) {
        d /= 4u;
        s /= 4u;
        n /= 4u;
        // All of a thread's loads (CHUNK / 1024 of them) before its stores.
        uint4 v[4];
        [unroll]
        for (uint k = 0u; k < 4u; k++) {
            if (t + 64u * k < n) v[k] = from4[s + t + 64u * k];
        }
        [unroll]
        for (uint j = 0u; j < 4u; j++) {
            if (t + 64u * j < n) to4[d + t + 64u * j] = v[j];
        }
    } else {
        [loop]
        for (uint i = t; i < n; i += 64u) {
            to[d + i] = from[s + i];
        }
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
                    root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 2),
                    root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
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

/// `LARP_COPY_SCATTER=2`: the dispatches' compute queue, its fence, the
/// last value signalled, the copy queue's fence value it last waited for,
/// and the value the copy queue is still to wait for (0: none).
struct Own {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    sent: std::sync::atomic::AtomicU64,
    waited: std::sync::atomic::AtomicU64,
    behind: std::sync::atomic::AtomicU64,
}

fn own(device: &ID3D12Device) -> Option<&'static Own> {
    static OWN: OnceLock<Option<Own>> = OnceLock::new();
    OWN.get_or_init(|| {
        // SAFETY: plain creations on a live device.
        let made = unsafe {
            (|| -> windows::core::Result<Own> {
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                        // Ahead of the title's work for the SMs: its lists wait for these.
                        Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                        ..Default::default()
                    })?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                Ok(Own {
                    queue,
                    fence,
                    sent: std::sync::atomic::AtomicU64::new(0),
                    waited: std::sync::atomic::AtomicU64::new(0),
                    behind: std::sync::atomic::AtomicU64::new(0),
                })
            })()
        };
        made.map_err(|e| tracing::warn!(error = %e, "LARP_COPY_SCATTER=2: no compute queue")).ok()
    })
    .as_ref()
}

/// `LARP_COPY_SCATTER=2`: compute lists with their allocators and the
/// submission that last ran them: one whose submission has finished is
/// used again.
static OWN_LISTS: Mutex<Vec<(u64, ID3D12CommandAllocator, ID3D12GraphicsCommandList)>> = Mutex::new(Vec::new());

/// Table buffers (upload memory) with the submission that last read them:
/// one whose submission has finished is used again.
static TABLES: Mutex<Vec<(u64, ID3D12Resource, usize, u64)>> = Mutex::new(Vec::new());
const TABLE_BYTES: u64 = 1 << 20;
/// The most bytes a group copies (the shader's uint4 path takes 4 x 1 KB).
const CHUNK: u64 = 4096;

/// Since the last line: dispatches, pieces, bytes; then the heap's copies
/// (made apart) of up to 256 bytes, 1 KB, 4 KB, more, and their bytes.
static COUNTS: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

/// A heap copy made apart of `len` bytes, for the line's sizes.
pub(crate) fn sized(len: u64) {
    let b = match len {
        0..=256 => 0,
        257..=1024 => 1,
        1025..=4096 => 2,
        _ => 3,
    };
    COUNTS[3 + 2 * b].fetch_add(1, Ordering::Relaxed);
    COUNTS[4 + 2 * b].fetch_add(len, Ordering::Relaxed);
}

/// The line of [`COUNTS`] per frame, with `LARP_SUBMIT_TIMES`.
pub(crate) fn line(frames: f64) {
    let c = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if on() {
        tracing::info!(
            "copy scatter a frame (LARP_COPY_SCATTER): {:.1} dispatches of {:.0} pieces ({:.2} MB); the heap's copies made apart              up to 256 bytes {:.0} ({:.2} MB), 1 KB {:.0} ({:.2}), 4 KB {:.0} ({:.2}), more {:.0} ({:.2})",
            c[0],
            c[1],
            c[2] / 1e6,
            c[3],
            c[4] / 1e6,
            c[5],
            c[6] / 1e6,
            c[7],
            c[8] / 1e6,
            c[9],
            c[10] / 1e6,
        );
    }
}

impl Host {
    /// Whether the fed heap's copies into `to` can go as dispatches.
    pub(crate) fn scatter_usable(&self, to: &ID3D12Resource) -> bool {
        // SAFETY: a plain query of a live buffer.
        on() && unsafe { to.GetDesc() }.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
            && pipe(&self.device).is_some()
            && (mode() != 2 || own(&self.device).is_some())
    }

    /// Ahead of submission `number`'s lists, behind the copies sent before:
    /// `pieces` (`(from, offset, at, len)`, apart, on whole dwords) into
    /// `to`; the copy queue's next signal is behind them once
    /// [`Host::scatter_behind`] is called (`=2`). The caller keeps
    /// the upload buffers until `number` has finished, as for
    /// [`Host::copy_send`].
    pub(crate) fn scatter_send(&self, number: u64, to: &ID3D12Resource, pieces: &mut [(&ID3D12Resource, u64, u64, u64)]) {
        let Some(pipe) = pipe(&self.device) else { return };
        if pieces.is_empty() {
            return;
        }
        pieces.sort_by_key(|p| p.0.as_raw() as usize);
        // A group copies at most `CHUNK` bytes: one long piece (the heap's
        // first fill, 174 MB) is not one group's work.
        let entries: usize = pieces.iter().map(|p| p.3.div_ceil(CHUNK) as usize).sum();
        let need = entries as u64 * 12;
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
        let words = unsafe { std::slice::from_raw_parts_mut(data as *mut u32, entries * 3) };
        // Per upload buffer: its entries `[first, end)`.
        let mut groups: Vec<(&ID3D12Resource, usize, usize)> = Vec::new();
        let mut n = 0;
        for &(from, offset, at, len) in pieces.iter() {
            match groups.last_mut() {
                Some(g) if g.0.as_raw() == from.as_raw() => {}
                _ => groups.push((from, n, n)),
            }
            let mut k = 0;
            while k < len {
                let l = (len - k).min(CHUNK);
                words[3 * n..3 * n + 3].copy_from_slice(&[((at + k) / 4) as u32, ((offset + k) / 4) as u32, (l / 4) as u32]);
                n += 1;
                k += l;
            }
            groups.last_mut().expect("pushed above").2 = n;
        }
        // SAFETY: an open list of ours; the buffers live until `number` has
        // finished (the caller's, the table here).
        let record = |list: &ID3D12GraphicsCommandList| unsafe {
            // Behind the writes of what the queue ran before.
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
            list.SetComputeRootSignature(&pipe.root);
            list.SetPipelineState(&pipe.pso);
            list.SetComputeRootShaderResourceView(1, table.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, to.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(5, to.GetGPUVirtualAddress());
            for &(from, s, e) in &groups {
                list.SetComputeRootShaderResourceView(2, from.GetGPUVirtualAddress());
                list.SetComputeRootShaderResourceView(4, from.GetGPUVirtualAddress());
                for first in (s..e).step_by(65_535) {
                    let count = (e - first).min(65_535) as u32;
                    list.SetComputeRoot32BitConstants(0, 1, [first as u32].as_ptr().cast(), 0);
                    list.Dispatch(count, 1, 1);
                    COUNTS[0].fetch_add(1, Ordering::Relaxed);
                }
            }
            list.Close()
        };
        if mode() == 2 {
            self.scatter_own(number, record);
        } else {
            let Some((lease, list)) = self.copy_list() else {
                fail(format_args!("no list for the copy queue"));
            };
            let sent = crate::submitzones::host(|| -> windows::core::Result<()> {
                record(&list)?;
                // SAFETY: our queue and a closed list of its type.
                unsafe { self.copy_queue.ExecuteCommandLists(&[Some(list.cast()?)]) };
                Ok(())
            });
            if let Err(e) = sent {
                fail(format_args!("the fed heap's copies could not be sent as dispatches ({e})"));
            }
            keep_copy(number, (lease, list));
            COPY_COUNTS[COPY_LIST_COUNT].fetch_add(1, Ordering::Relaxed);
        }
        TABLES.lock().unwrap_or_else(|e| e.into_inner()).push((number, table, data, cap));
        COUNTS[1].fetch_add(pieces.len() as u64, Ordering::Relaxed);
        COUNTS[2].fetch_add(pieces.iter().map(|p| p.3).sum::<u64>(), Ordering::Relaxed);
        if mode() == 1 {
            COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
        }
    }

    /// `LARP_COPY_SCATTER=2`, after this submission's copy-queue copies (which
    /// write no byte the dispatches write, so they run beside them): the
    /// copy queue waits for the dispatches sent, so its next signal is behind them.
    pub(crate) fn scatter_behind(&self) {
        let Some(own) = (mode() == 2).then(|| own(&self.device)).flatten() else { return };
        let value = own.behind.swap(0, Ordering::Relaxed);
        if value == 0 {
            return;
        }
        // SAFETY: our queue and fence, at a value signalled on the dispatches' queue.
        if let Err(e) = unsafe { self.copy_queue.Wait(&own.fence, value) } {
            fail(format_args!("the copy queue could not be told to wait for the dispatches ({e})"));
        }
        COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
    }

    /// `LARP_COPY_SCATTER=2`: what `record` records, on the dispatches' own
    /// queue behind everything sent to the copy queue so far (whose writes
    /// into the fed heap came first); [`Host::scatter_behind`] puts the copy
    /// queue behind it.
    fn scatter_own(&self, number: u64, record: impl FnOnce(&ID3D12GraphicsCommandList) -> windows::core::Result<()>) {
        let Some(own) = own(&self.device) else { return };
        let finished = FINISHED.load(Ordering::Acquire);
        let kept = {
            let mut pool = OWN_LISTS.lock().unwrap_or_else(|e| e.into_inner());
            pool.iter().position(|l| l.0 <= finished).map(|i| pool.swap_remove(i))
        };
        let sent = crate::submitzones::host(|| -> windows::core::Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> {
            // SAFETY: an allocator and list whose submission has finished, or
            // new ones; our queues and fences.
            unsafe {
                let (allocator, list) = match kept {
                    Some((_, allocator, list)) => {
                        allocator.Reset()?;
                        list.Reset(&allocator, None)?;
                        (allocator, list)
                    }
                    None => {
                        let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
                        let list: ID3D12GraphicsCommandList =
                            self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None)?;
                        (allocator, list)
                    }
                };
                record(&list)?;
                if COPIES_UNSIGNALLED.swap(false, Ordering::Relaxed) {
                    let value = self.copy_sent.load(Ordering::Acquire) + 1;
                    self.copy_queue.Signal(&self.copy_fence, value)?;
                    self.copy_sent.store(value, Ordering::Release);
                    COPY_COUNTS[COPY_SIGNAL_COUNT].fetch_add(1, Ordering::Relaxed);
                }
                let behind = self.copy_sent.load(Ordering::Acquire);
                if behind > own.waited.swap(behind, Ordering::Relaxed) {
                    own.queue.Wait(&self.copy_fence, behind)?;
                }
                own.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                let value = own.sent.fetch_add(1, Ordering::Relaxed) + 1;
                own.queue.Signal(&own.fence, value)?;
                own.behind.store(value, Ordering::Relaxed);
                Ok((allocator, list))
            }
        });
        match sent {
            Ok((allocator, list)) => OWN_LISTS.lock().unwrap_or_else(|e| e.into_inner()).push((number, allocator, list)),
            Err(e) => fail(format_args!("the fed heap's copies could not be sent as dispatches ({e})")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::paint;

    #[test]
    fn the_shader_compiles() {
        super::compile(super::SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1")).expect("compiles");
    }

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
