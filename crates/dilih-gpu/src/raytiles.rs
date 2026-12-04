//! The title's sort of its volumetric ray tiles, left out (`DILIH_RAY_TILE_SORT`).
//!
//! The title's fog and clouds are marched at 3/8 of the render size, one ray for 2x2 of those
//! pixels, in tiles of 8x4 rays (42.7x21.3 render pixels). Each frame it lists the tiles by what
//! their rays meet, sorts each list by the rays' length (`CS_SortRayTiles`, two passes of a radix
//! sort in one group of 256 threads, back into the buffer it read) and marches each list with an
//! indirect dispatch, one tile a group. The sort only changes the order the tiles are marched in.
//!
//! On a host of 32-lane waves the translated sort can lose tiles: its loops over the list have
//! group barriers inside (the translation's), and the threads leave them after a different number
//! of rounds. A host wave whose 32 threads all have fewer tiles than the others' leaves early, and
//! its next barriers meet the other waves' barriers of earlier rounds: it adds up the histogram
//! before they filled it, and two tiles go to one place. A tile lost is not marched and keeps what
//! it held, for as long as the list keeps that length: the sky of the shot before, over a wall or
//! a head. `tests::short` says which lengths do it, and the test below finds exactly those on an
//! RTX 5080: none past 1,799 tiles, but more than half of those up to 1,020, all the tiles there
//! are with DLSS performance at 1440p (quality: 1,800; a 2560x1440 scene: 4,080).
//!
//! So with DLSS the sort is left out, which leaves the lists as the title classified them.
//! `DILIH_RAY_TILE_SORT=1` always sorts (as before), `=0` never does.
//!
//! The translator now gives such programs a form in which one host wave goes round as the
//! console wave does (`DILIH_BARRIER_LOOPS`, on unless `0`; #92), and the test below finds no
//! length that loses a tile with it. The sort's default here stays as it was until a run with
//! `DILIH_RAY_TILE_SORT=1` shows no patches.
//!
//! Live (`DILIH_LIVE_FILE`): read at each of the sort's dispatches. The sort only reorders the
//! list in place, so a frame half with and half without it is no harm. Made live to tell, in one
//! run, whether the soft black blobs at the top of native ray-traced frames (the roof edge in the
//! cinematic house shot, AO71/AO120) are tiles this sort loses (research note
//! 2026-12-03-cloud-shadow).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::pipeline::host::HostPipeline;

/// Whether the program's name (as its container carries it) is the sort's.
pub(crate) fn is_sort(name: &str) -> bool {
    name.contains("CS_SortRayTiles")
}

/// `DILIH_RAY_TILE_SORT`: the sort is left out with `0`, never with another value, and, unset,
/// where DLSS does the title's upscaling.
#[cfg(test)]
fn leaves_out(value: Option<&str>, dlss: bool) -> bool {
    decide(read(value), dlss)
}

/// The switch's text as a live value: [`UNSET`], [`OUT`] (`0`) or [`RUN`] (anything else).
const UNSET: u64 = 0;
const OUT: u64 = 1;
const RUN: u64 = 2;

fn read(value: Option<&str>) -> u64 {
    match value.map(str::trim) {
        None | Some("") => UNSET,
        Some("0") => OUT,
        Some(_) => RUN,
    }
}

fn decide(value: u64, dlss: bool) -> bool {
    match value {
        UNSET => dlss,
        v => v == OUT,
    }
}

static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// Whether this dispatch of `p` is the sort and is left out; counted.
pub(crate) fn left_out(p: &HostPipeline) -> bool {
    if !p.stages.first().is_some_and(|s| s.shader.ray_tile_sort) {
        return false;
    }
    static SORT: crate::live::Switch = crate::live::Switch::new("DILIH_RAY_TILE_SORT", read);
    static DLSS: OnceLock<bool> = OnceLock::new();
    // The last decision logged, plus one (0: none yet), so that a live change is said once.
    static TOLD: AtomicU64 = AtomicU64::new(0);
    let on = decide(SORT.get(), *DLSS.get_or_init(crate::streamline::upscaling));
    if TOLD.swap(u64::from(on) + 1, Relaxed) != u64::from(on) + 1 {
        tracing::info!(left_out = on, "ray tiles (DILIH_RAY_TILE_SORT): the title's sort of its fog and cloud tiles is {}", if on { "left out" } else { "run" });
    }
    if on {
        LEFT_OUT.fetch_add(1, Relaxed);
    }
    on
}

/// For the frame lines: the sorts left out since the last one.
pub(crate) fn line(frames: f64) {
    let n = LEFT_OUT.swap(0, Relaxed);
    if n > 0 {
        tracing::info!(
            "ray tiles (DILIH_RAY_TILE_SORT): sorts of the title's fog and cloud tiles left out per frame: {:.2}",
            n as f64 / frames.max(1.0)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether, for a list of `count` tiles, the last host wave of 32 of the sort's 256 threads
    /// takes fewer rounds than the others: thread `i` takes the tiles from `i * rounds` on,
    /// `rounds = ceil(count / 256)` of them, and that wave's first thread is 224.
    fn short(count: u32) -> bool {
        let rounds = count.div_ceil(256);
        rounds > 1 && count < 225 * rounds
    }

    #[test]
    fn the_sort_is_told_by_its_name() {
        assert!(is_sort("CS_SortRayTiles_663796eb"));
        assert!(!is_sort("CS_ClassifyRayTiles_b9fc98e5"));
    }

    #[test]
    fn the_live_value_decides_as_the_text_did() {
        for dlss in [false, true] {
            for text in [None, Some(""), Some("0"), Some(" 0 "), Some("1"), Some("x")] {
                assert_eq!(decide(read(text), dlss), leaves_out(text, dlss));
            }
        }
    }

    #[test]
    fn unset_follows_dlss_and_a_value_decides() {
        assert!(leaves_out(None, true) && !leaves_out(None, false));
        assert!(leaves_out(Some(""), true) && !leaves_out(Some(" "), false));
        for dlss in [false, true] {
            assert!(leaves_out(Some("0"), dlss));
            assert!(!leaves_out(Some("1"), dlss));
        }
    }

    /// The lengths at which a whole host wave leaves the loops early: windows that end at 1,799.
    #[test]
    fn short_lists_let_a_host_wave_leave_early() {
        let windows: Vec<(u32, u32)> = (1..=4096).filter(|&c| short(c)).fold(Vec::new(), |mut all, c| {
            match all.last_mut() {
                Some((_, end)) if *end + 1 == c => *end = c,
                _ => all.push((c, c)),
            }
            all
        });
        assert_eq!(windows, [(257, 449), (513, 674), (769, 899), (1025, 1124), (1281, 1349), (1537, 1574), (1793, 1799)]);
    }

    /// With the book of the title's shaders named by `DILIH_RAY_TILES_BOOK` (not part of the
    /// repository): its sort, translated for this card, run over lists of many lengths, printing
    /// which lose tiles. With `DILIH_BARRIER_LOOPS` on (the default) no length may lose one;
    /// with it off, only the lengths where a host wave leaves early ([`short`]) may. Without
    /// the book nothing is checked.
    #[test]
    fn the_titles_sort_keeps_every_tile() {
        let Some(book) = std::env::var_os("DILIH_RAY_TILES_BOOK") else { return };
        let container = find_sort(&book).expect("no CS_SortRayTiles in the book");
        crate::host::host().expect("a host device");
        let dxil = crate::shader_cache::host_shader(&container).expect("it translates").dxil;
        let mut card = card::Card::new(&dxil);
        let (mut bad, mut wrong) = (Vec::new(), Vec::new());
        let fixed = dilih_shader::emit::barrier_loops::on();
        // every window's ends and a spread through it, and lengths past the last window
        let edges = [256, 257, 300, 448, 449, 450, 512, 513, 674, 675, 768, 769, 899, 900, 1020, 1024, 1025, 1124, 1125];
        let more = [1280, 1281, 1349, 1350, 1536, 1537, 1574, 1575, 1792, 1793, 1799, 1800, 2048, 3000, 4020, 4080];
        let mut counts: Vec<u32> = (1..=64).map(|i| i * 29).chain((1..=200).map(|i| i * 9)).chain(edges).chain(more).collect();
        counts.sort_unstable();
        counts.dedup();
        for count in counts {
            // Tile x and y, and the rays' length as a half float, above 0.
            let keys: Vec<u32> = (0..count).map(|i: u32| ((0x3c00 + i.wrapping_mul(2_654_435_761) % 0x3000) << 16) | ((i / 60) << 8) | (i % 60)).collect();
            let lost: Vec<usize> = (0..4)
                .map(|_| {
                    let mut out = card.sort(&keys);
                    out.sort_unstable();
                    let mut all = keys.clone();
                    all.sort_unstable();
                    all.iter().filter(|k| out.binary_search(k).is_err()).count()
                })
                .collect();
            if lost.iter().any(|&l| l > 0) {
                bad.push((count, lost));
                if !short(count) {
                    wrong.push(count);
                }
            }
        }
        println!("lengths that lose tiles (of 4 runs each; DILIH_BARRIER_LOOPS {}): {bad:?}", if fixed { "on" } else { "off" });
        if fixed {
            assert!(bad.is_empty(), "lost with the barrier loops routed: {bad:?}");
        }
        assert!(wrong.is_empty(), "lost where no host wave leaves early: {wrong:?}");
    }

    /// With the book (`DILIH_RAY_TILES_BOOK`): the title's console wave64 compute programs
    /// that `DILIH_BARRIER_LOOPS` sends to an exact form on this card, translated as a run
    /// translates them, by name (no code), with why and the form. Checks only that the sort is
    /// among them. `DILIH_BARRIER_SCAN_OUT=<file>`: each program's hash and the hash of its
    /// translation, to compare a run with the switch off (`0`) against one with it on.
    #[test]
    fn the_books_programs_with_barriers_in_loops() {
        let Some(book) = std::env::var_os("DILIH_RAY_TILES_BOOK") else { return };
        let on = dilih_shader::emit::barrier_loops::on();
        let mut out_lines = Vec::new();
        crate::host::host().expect("a host device");
        let bytes = std::fs::read(book).expect("the book");
        let (mut compute, mut wave64, mut failed) = (0, 0, 0);
        let mut routed = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut at = 0;
        while let Some(head) = bytes.get(at..at + 37) {
            let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]) as usize;
            let Some(container) = bytes.get(at + 37..at + 37 + size) else { break };
            at += 37 + size;
            let hash = blake3::hash(container).to_hex();
            if !seen.insert(hash) {
                continue;
            }
            let Ok(c) = dilih_shader::dxbc::Container::parse(container) else { continue };
            let Some(part) = c.part(dilih_shader::dxbc::FourCC::DXIL).or(c.part(dilih_shader::dxbc::FourCC::ACCC)) else { continue };
            let Ok(programs) = dilih_shader::native_programs(part.data) else { continue };
            let Some(native) = programs.into_iter().find(|p| p.stage == dilih_shader::HwStage::Cs) else { continue };
            compute += 1;
            if !native.wave64 {
                continue;
            }
            wave64 += 1;
            let run = || dilih_shader::emit::translate(container);
            let out = if dilih_shader::emit::programs_named_by_hash() { dilih_shader::emit::with_program(&hash[..16], run) } else { run() };
            failed += usize::from(out.is_err());
            let name = crate::pipeline::program_name(container).unwrap_or_default();
            out_lines.push(format!("{} {} {name}", &hash[..16], out.as_ref().map_or_else(|_| "-".to_owned(), |s| blake3::hash(&s.dxil).to_hex()[..16].to_owned())));
            if let Some(route) = dilih_shader::emit::barrier_loops::take_route() {
                let threads = match native.io {
                    dilih_shader::native::StageIo::Cs(cs) => cs.threads.iter().product::<u32>(),
                    _ => 0,
                };
                routed.push(format!("{name} {} ({threads} threads): {}; {}{}", &hash[..16], route.why.text(), route.form.text(), if out.is_err() { "; DOES NOT TRANSLATE" } else { "" }));
            }
        }
        if let Some(file) = std::env::var_os("DILIH_BARRIER_SCAN_OUT") {
            std::fs::write(file, out_lines.join("
")).expect("the scan's file");
        }
        if !on {
            return;
        }
        routed.sort();
        println!("{compute} compute programs, {wave64} console wave64 ({failed} do not translate), {} routed:", routed.len());
        for r in &routed {
            println!("  {r}");
        }
        assert!(routed.iter().any(|r| r.contains("CS_SortRayTiles")), "the sort is routed");
    }

    /// The sort's container in the book: entries of stage, hash (32), length (4), container.
    fn find_sort(book: &std::ffi::OsStr) -> Option<Vec<u8>> {
        let bytes = std::fs::read(book).ok()?;
        let mut at = 0;
        while let Some(head) = bytes.get(at..at + 37) {
            let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]) as usize;
            let container = bytes.get(at + 37..at + 37 + size)?;
            if container.windows(16).any(|w| w == b"CS_SortRayTiles_") {
                return Some(container.to_vec());
            }
            at += 37 + size;
        }
        None
    }

    /// The translated sort on the host device, with a heap laid out as its descriptors are.
    mod card {
        use windows::Win32::Graphics::Direct3D::*;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::core::Interface;

        const ROOM: u32 = 8192;
        /// The descriptor of the title's common table, and the list's three buffers'.
        const COMMON: u32 = 8;
        const OWN: u32 = 0;

        pub(super) struct Card {
            device: ID3D12Device,
            queue: ID3D12CommandQueue,
            allocator: ID3D12CommandAllocator,
            list: ID3D12GraphicsCommandList,
            fence: ID3D12Fence,
            value: u64,
            root: ID3D12RootSignature,
            pso: ID3D12PipelineState,
            heap: ID3D12DescriptorHeap,
            /// Counts, scratch list, list; constants (upload); words up; words back.
            buffers: [ID3D12Resource; 6],
        }

        fn buffer(device: &ID3D12Device, size: u64, kind: D3D12_HEAP_TYPE) -> ID3D12Resource {
            let (state, flags) = match kind {
                D3D12_HEAP_TYPE_UPLOAD => (D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE),
                D3D12_HEAP_TYPE_READBACK => (D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE),
                _ => (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
            let mut made = None;
            // SAFETY: a plain buffer.
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }.unwrap();
            made.unwrap()
        }

        fn write(buffer: &ID3D12Resource, at: usize, words: &[u32]) {
            let mut p = std::ptr::null_mut();
            // SAFETY: an upload buffer big enough for the words.
            unsafe {
                buffer.Map(0, None, Some(&mut p)).unwrap();
                std::ptr::copy_nonoverlapping(words.as_ptr(), p.cast::<u32>().add(at), words.len());
                buffer.Unmap(0, None);
            }
        }

        impl Card {
            pub(super) fn new(dxil: &[u8]) -> Card {
                let device = crate::host::host().unwrap().device.clone();
                // SAFETY: plain creation; every description lives through its call.
                unsafe {
                    let param = D3D12_ROOT_PARAMETER {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                        Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 } },
                        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                    };
                    let desc = D3D12_ROOT_SIGNATURE_DESC {
                        NumParameters: 1,
                        pParameters: &param,
                        Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                        ..Default::default()
                    };
                    let mut blob: Option<ID3DBlob> = None;
                    D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1_0, &mut blob, None).unwrap();
                    let blob = blob.unwrap();
                    let root: ID3D12RootSignature = device
                        .CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()))
                        .unwrap();
                    let pso = device
                        .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                            pRootSignature: std::mem::transmute_copy(&root),
                            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr().cast(), BytecodeLength: dxil.len() },
                            ..Default::default()
                        })
                        .unwrap();
                    let queue = device
                        .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                        .unwrap();
                    let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                    let list: ID3D12GraphicsCommandList =
                        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                    list.Close().unwrap();
                    let heap: ID3D12DescriptorHeap = device
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                            NumDescriptors: 1_000_000,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .unwrap();
                    let bytes = u64::from(ROOM) * 4;
                    let gpu = || buffer(&device, bytes, D3D12_HEAP_TYPE_DEFAULT);
                    let buffers = [
                        gpu(),
                        gpu(),
                        gpu(),
                        buffer(&device, 65536 + 256, D3D12_HEAP_TYPE_UPLOAD),
                        buffer(&device, bytes * 2, D3D12_HEAP_TYPE_UPLOAD),
                        buffer(&device, bytes, D3D12_HEAP_TYPE_READBACK),
                    ];
                    let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
                    let base = heap.GetCPUDescriptorHandleForHeapStart();
                    let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base.ptr + i as usize * step };
                    for (i, buffer) in buffers[..3].iter().enumerate() {
                        let (format, flags) = if i == 0 {
                            (DXGI_FORMAT_R32_TYPELESS, D3D12_BUFFER_UAV_FLAG_RAW)
                        } else {
                            (DXGI_FORMAT_R32_FLOAT, D3D12_BUFFER_UAV_FLAG_NONE)
                        };
                        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: format,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV { NumElements: ROOM, Flags: flags, ..Default::default() },
                            },
                        };
                        device.CreateUnorderedAccessView(buffer, None::<&ID3D12Resource>, Some(&desc), at(OWN + i as u32));
                    }
                    // The title's common constants: descriptor 101 of its common table.
                    device.CreateConstantBufferView(
                        Some(&D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: buffers[3].GetGPUVirtualAddress(), SizeInBytes: 65536 }),
                        at(COMMON + 101),
                    );
                    write(&buffers[3], 0, &vec![0; 16384 + 64]);
                    // Tables by 32 bytes a descriptor: the common one, the program's own.
                    write(&buffers[3], 16384 + 4, &[COMMON * 32, OWN * 32, 0, 0]);
                    let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                    Card { device, queue, allocator, list, fence, value: 0, root, pso, heap, buffers }
                }
            }

            /// `keys` after one group of the sort.
            pub(super) fn sort(&mut self, keys: &[u32]) -> Vec<u32> {
                let bytes = u64::from(ROOM) * 4;
                let [counts, scratch, tiles, constants, up, back] = &self.buffers;
                let mut words = vec![0u32; ROOM as usize * 2];
                words[0] = keys.len() as u32;
                words[ROOM as usize..][..keys.len()].copy_from_slice(keys);
                write(up, 0, &words);
                // SAFETY: our own list and resources, waited for before they are used again.
                unsafe {
                    self.allocator.Reset().unwrap();
                    self.list.Reset(&self.allocator, &self.pso).unwrap();
                    self.list.CopyBufferRegion(counts, 0, up, 0, bytes);
                    self.list.CopyBufferRegion(tiles, 0, up, bytes, bytes);
                    let (copied, uav) = (D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                    self.list.ResourceBarrier(&[
                        crate::host::transition(counts, copied, uav),
                        crate::host::transition(tiles, copied, uav),
                        crate::host::transition(scratch, D3D12_RESOURCE_STATE_COMMON, uav),
                    ]);
                    self.list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
                    self.list.SetComputeRootSignature(&self.root);
                    self.list.SetComputeRootConstantBufferView(0, constants.GetGPUVirtualAddress() + 65536);
                    self.list.Dispatch(1, 1, 1);
                    self.list.ResourceBarrier(&[crate::host::transition(tiles, uav, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    self.list.CopyBufferRegion(back, 0, tiles, 0, bytes);
                    self.list.Close().unwrap();
                    self.queue.ExecuteCommandLists(&[Some(self.list.cast().unwrap())]);
                    self.value += 1;
                    self.queue.Signal(&self.fence, self.value).unwrap();
                    let began = std::time::Instant::now();
                    while self.fence.GetCompletedValue() < self.value {
                        assert!(began.elapsed().as_secs() < 20, "the card does not answer");
                        std::thread::yield_now();
                    }
                    self.device.GetDeviceRemovedReason().unwrap();
                    let mut p = std::ptr::null_mut();
                    back.Map(0, None, Some(&mut p)).unwrap();
                    let out = std::slice::from_raw_parts(p.cast::<u32>(), keys.len()).to_vec();
                    back.Unmap(0, None);
                    out
                }
            }
        }
    }
}
