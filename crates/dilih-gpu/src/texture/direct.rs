//! Copies into aliased views, texture to texture (`DILIH_ALIAS_DIRECT=1`; off by
//! default until a game run has tested it).
//!
//! The title packs light as R9G9B9E5 into R32_UINT textures with compute
//! shaders and samples them through R9G9B9E5 views placed at the textures'
//! addresses (`crate::resource::alias_of`). On the host the two are two
//! textures, and the written one is copied into the other
//! ([`super::alias`]): once a frame for each such view shaders pick by
//! index, 59 of them in a run of the island (11 of 2560x1440, 8 of
//! 1280x720, 2048x2048 ...), 260 MB of texels a frame.
//!
//! Each went through a buffer: texture to buffer, buffer to texture, with
//! the buffer moved between three states. That was written when no other
//! way was known between two formats of one texel width. There is one for
//! this pair: a copy between R32_UINT or R32_SINT and R9G9B9E5_SHAREDEXP
//! of the same size is a "reinterpret copy", which leaves the data as it
//! is (Direct3D 10.1's format conversion; Direct3D 12 documents it for
//! `CopyResource` and `CopyTextureRegion`). So these copies move each texel
//! once, not twice, and record one command a level, not two and three
//! barriers.
//!
//! The same texels arrive: the test below copies that way on a device of
//! its own and compares every one. Without `DILIH_ALIAS_DIRECT=1`: through
//! the buffer, as before. Every other pair of formats goes through the
//! buffer as before whatever the switch says.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R9G9B9E5_SHAREDEXP, DXGI_FORMAT_R32_SINT, DXGI_FORMAT_R32_UINT,
};

/// The name of the frame's copies into aliased views in the pipeline
/// profile (`DILIH_PSO_PROF`): a run of their own, where they were counted
/// to whichever pipeline's draw found them due (the first of the frame
/// that picks views by index).
pub(crate) const RUN: &str = "the layer's copies into aliased views (DILIH_PICKED_ALIAS)";

/// Since the start: levels copied texture to texture, and through a buffer.
pub(crate) static COPIES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `DILIH_ALIAS_DIRECT` (on by default since 2026-12-03; `=0`: every copy through a buffer). AO61: the
/// copies into aliased views 0.59 ms of the card a frame with it, AO166 without it 1.59 ms; picture right.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_ALIAS_DIRECT").is_none_or(|v| v != "0"))
}

/// Whether the host copies a texture of format `written` into one of format
/// `read`, level for level, as it does between two of one format: the
/// 32-bit integers and the packed 32-bit float colour, either way.
pub(crate) fn copies(written: DXGI_FORMAT, read: DXGI_FORMAT) -> bool {
    let integer = |f: DXGI_FORMAT| f == DXGI_FORMAT_R32_UINT || f == DXGI_FORMAT_R32_SINT;
    let packed = |f: DXGI_FORMAT| f == DXGI_FORMAT_R9G9B9E5_SHAREDEXP;
    (integer(written) && packed(read)) || (packed(written) && integer(read))
}

/// For the lines since the start.
pub(crate) fn line() {
    let [straight, through] = [0, 1].map(|i| COPIES[i].load(Relaxed));
    if straight + through > 0 {
        tracing::info!(
            "since the start: {straight} levels copied into aliased views texture to texture (DILIH_ALIAS_DIRECT={}), \
             {through} through a buffer (each texel moved twice)",
            u8::from(on())
        );
    }
}

/// On a device of the tests' own, without the title: the copy this module
/// relies on, and what it saves.
///
/// They run on the SOFTWARE adapter unless `DILIH_ALIAS_TEST_CARD=1`. The
/// check has the debug layer on if Windows has it: a copy between two formats
/// the runtime does not take is then refused and named, not handed to a
/// driver.
#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIFactory6,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::Interface;

    use super::*;
    use crate::host::{transition, warp_adapter};

    #[test]
    fn only_the_32_bit_integers_and_the_packed_colour_are_copied_straight() {
        assert!(copies(DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R9G9B9E5_SHAREDEXP));
        assert!(copies(DXGI_FORMAT_R32_SINT, DXGI_FORMAT_R9G9B9E5_SHAREDEXP));
        assert!(copies(DXGI_FORMAT_R9G9B9E5_SHAREDEXP, DXGI_FORMAT_R32_UINT));
        // Other pairs of one texel width keep the buffer.
        assert!(!copies(DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R11G11B10_FLOAT));
        assert!(!copies(
            DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R9G9B9E5_SHAREDEXP
        ));
        assert!(!copies(DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R8G8B8A8_UNORM));
        assert!(!copies(DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32_UINT));
        assert!(!copies(
            DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
            DXGI_FORMAT_R9G9B9E5_SHAREDEXP
        ));
    }

    /// A device of the test's own with one list, open.
    struct Rig {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        event: HANDLE,
        /// The debug layer's messages, if it is on.
        messages: Option<ID3D12InfoQueue>,
        submitted: u64,
        card: bool,
    }

    /// Where a texture's levels and layers lie in a buffer of all of them.
    struct Laid {
        footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
        rows: Vec<u32>,
        total: u64,
    }

    /// `DILIH_ALIAS_TEST_CARD=1`: on the card.
    fn on_the_card() -> bool {
        std::env::var_os("DILIH_ALIAS_TEST_CARD").is_some_and(|v| v == "1")
    }

    impl Rig {
        /// `None` without a device. `layer`: with the debug layer, if
        /// Windows has it.
        fn new(card: bool, layer: bool) -> Option<Rig> {
            // SAFETY: plain object creation on a device of our own.
            unsafe {
                let mut layered = false;
                if layer {
                    let mut debug: Option<ID3D12Debug> = None;
                    layered = D3D12GetDebugInterface(&mut debug).is_ok() && debug.is_some();
                    debug.iter().for_each(|l| l.EnableDebugLayer());
                }
                let mut device: Option<ID3D12Device> = None;
                if card {
                    // (the system's default card, by its name)
                    let name = CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0))
                        .ok()
                        .and_then(|factory| factory.EnumAdapters1(0).ok())
                        .and_then(|adapter| adapter.GetDesc1().ok())
                        .map(|d| {
                            String::from_utf16_lossy(&d.Description)
                                .trim_end_matches('\0')
                                .to_owned()
                        });
                    eprintln!(
                        "the default card: {}",
                        name.as_deref().unwrap_or("not named")
                    );
                    D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
                } else {
                    let adapter = warp_adapter().ok()?;
                    D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
                }
                let device = device?;
                let messages = if layered {
                    device.cast::<ID3D12InfoQueue>().ok()
                } else {
                    None
                };
                eprintln!(
                    "alias copies, {}: debug layer {}",
                    if card {
                        "ON THE CARD"
                    } else {
                        "on the software adapter"
                    },
                    if messages.is_some() { "on" } else { "off" }
                );
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .ok()?;
                let allocator: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .ok()?;
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                    .ok()?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                let event = CreateEventW(None, false, false, None).ok()?;
                Some(Rig {
                    device,
                    queue,
                    allocator,
                    list,
                    fence,
                    event,
                    messages,
                    submitted: 0,
                    card,
                })
            }
        }

        /// Prints what the debug layer said since the last call; the first
        /// error among it.
        fn said(&self) -> Option<String> {
            let queue = self.messages.as_ref()?;
            let mut first_error = None;
            // SAFETY: each message is read into a buffer of the size the
            // queue reports, then the queue is emptied.
            unsafe {
                for i in 0..queue.GetNumStoredMessages() {
                    let mut size = 0;
                    if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                        continue;
                    }
                    let mut buffer = vec![0u64; size.div_ceil(8)];
                    let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                        let m = &*message;
                        let text =
                            std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                        let text = String::from_utf8_lossy(text);
                        let text = text.trim_end_matches('\0');
                        eprintln!(
                            "D3D12 says (severity {}, id {}): {text}",
                            m.Severity.0, m.ID.0
                        );
                        if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 && first_error.is_none() {
                            first_error = Some(text.to_owned());
                        }
                    }
                }
                queue.ClearStoredMessages();
            }
            first_error
        }

        /// Stops the test if the device is lost or the debug layer reported
        /// an error.
        fn check(&self, what: &str) {
            let error = self.said();
            // SAFETY: a plain query.
            let removed = unsafe { self.device.GetDeviceRemovedReason() };
            assert!(removed.is_ok(), "{what}: the device is lost: {removed:?}");
            assert!(
                error.is_none(),
                "{what}: the debug layer reports an error: {}",
                error.unwrap_or_default()
            );
        }

        /// Runs what the list holds, waits for the card and opens the list
        /// again.
        fn run(&mut self, what: &str) {
            self.submitted += 1;
            // What the layer said of the recording, before anything is sent.
            self.check(what);
            // SAFETY: our list, queue and fence; the allocator is reset only
            // after the card finished everything recorded from it.
            unsafe {
                self.list.Close().unwrap();
                self.check(what);
                let run: ID3D12CommandList = self.list.cast().unwrap();
                self.queue.ExecuteCommandLists(&[Some(run)]);
                self.queue.Signal(&self.fence, self.submitted).unwrap();
                self.fence
                    .SetEventOnCompletion(self.submitted, self.event)
                    .unwrap();
                let limit = if self.card { 5_000 } else { 60_000 };
                let waited = WaitForSingleObject(self.event, limit);
                self.check(what);
                assert!(
                    waited == WAIT_OBJECT_0,
                    "{what}: not finished within {limit} ms"
                );
                self.allocator.Reset().unwrap();
                self.list.Reset(&self.allocator, None).unwrap();
            }
        }

        fn buffer(
            &self,
            kind: D3D12_HEAP_TYPE,
            flags: D3D12_RESOURCE_FLAGS,
            state: D3D12_RESOURCE_STATES,
            bytes: u64,
        ) -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: kind,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            // SAFETY: plain buffer creation.
            unsafe {
                self.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        state,
                        None,
                        &mut out,
                    )
                    .unwrap();
            }
            out.unwrap()
        }

        /// A texture in the state copies into it need.
        fn texture(&self, desc: &D3D12_RESOURCE_DESC) -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            // SAFETY: plain texture creation; one that is no target has no
            // clear value.
            unsafe {
                self.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut out,
                    )
                    .unwrap();
            }
            out.unwrap()
        }

        fn laid(&self, desc: &D3D12_RESOURCE_DESC) -> Laid {
            let parts = parts(desc);
            let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); parts];
            let mut rows = vec![0u32; parts];
            let mut total = 0u64;
            // SAFETY: outputs for `parts` subresources.
            unsafe {
                self.device.GetCopyableFootprints(
                    desc,
                    0,
                    parts as u32,
                    0,
                    Some(footprints.as_mut_ptr()),
                    Some(rows.as_mut_ptr()),
                    None,
                    Some(&mut total),
                );
            }
            Laid {
                footprints,
                rows,
                total,
            }
        }
    }

    /// Levels times layers (a volume's slices are one part).
    fn parts(desc: &D3D12_RESOURCE_DESC) -> usize {
        let layers = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
            1
        } else {
            usize::from(desc.DepthOrArraySize)
        };
        usize::from(desc.MipLevels) * layers
    }

    fn desc(
        dimension: D3D12_RESOURCE_DIMENSION,
        size: (u64, u32, u16),
        levels: u16,
        format: DXGI_FORMAT,
        flags: D3D12_RESOURCE_FLAGS,
    ) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: dimension,
            Width: size.0,
            Height: size.1,
            DepthOrArraySize: size.2,
            MipLevels: levels,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: flags,
            ..Default::default()
        }
    }

    /// A place in a buffer, for a copy.
    fn place(
        buffer: &ID3D12Resource,
        footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    ) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: *footprint,
            },
        }
    }

    /// A level of a layer of a texture, for a copy.
    fn part(texture: &ID3D12Resource, index: usize) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: index as u32,
            },
        }
    }

    /// The texel the test writes at `(x, y)` of part `part`: every bit
    /// takes both values somewhere, and no two neighbours are alike.
    fn texel(part: usize, x: u32, y: u32) -> u32 {
        let h = (x.wrapping_mul(0x9E37_79B9)
            ^ y.wrapping_mul(0x85EB_CA6B)
            ^ (part as u32).wrapping_mul(0xC2B2_AE35))
        .rotate_left(13);
        match (x + y) % 7 {
            0 => 0,
            1 => u32::MAX,
            _ => h.wrapping_mul(0x27D4_EB2F),
        }
    }

    /// Where texel `(x, y)` of slice `z` of a part lies in a buffer laid out
    /// by `footprint`, `rows` rows a slice.
    fn at(
        footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        rows: u32,
        x: u32,
        y: u32,
        z: u32,
    ) -> usize {
        footprint.Offset as usize
            + ((z * rows + y) as usize) * footprint.Footprint.RowPitch as usize
            + x as usize * 4
    }

    /// Texels written into an R32_UINT texture arrive in an R9G9B9E5 texture
    /// of the same shape bit for bit by one copy a level, texture to texture:
    /// a texture of several levels and layers, and a volume.
    #[test]
    fn packed_light_is_copied_texture_to_texture_bit_for_bit() {
        let Some(mut rig) = Rig::new(on_the_card(), true) else {
            eprintln!("no device: not run");
            return;
        };
        // The written texture as the title's are (unordered access), in two
        // shapes: levels and layers, and a volume.
        let shapes = [
            (
                D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                (67u64, 35u32, 2u16),
                3u16,
            ),
            (D3D12_RESOURCE_DIMENSION_TEXTURE3D, (16, 12, 8), 1),
        ];
        for (dimension, size, levels) in shapes {
            let of_written = desc(
                dimension,
                size,
                levels,
                DXGI_FORMAT_R32_UINT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            );
            let of_read = desc(
                dimension,
                size,
                levels,
                DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
                D3D12_RESOURCE_FLAG_NONE,
            );
            let (laid, read_laid) = (rig.laid(&of_written), rig.laid(&of_read));
            // (What `alias` asks before it copies: the two formats lay their
            // levels out alike.)
            assert_eq!(laid.total, read_laid.total);
            for (a, b) in laid.footprints.iter().zip(&read_laid.footprints) {
                let of = |f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| {
                    (
                        f.Offset,
                        f.Footprint.Width,
                        f.Footprint.Height,
                        f.Footprint.Depth,
                        f.Footprint.RowPitch,
                    )
                };
                assert_eq!(of(a), of(b));
            }
            let upload = rig.buffer(
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                laid.total,
            );
            let back = rig.buffer(
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
                laid.total,
            );
            // SAFETY: the buffer is `total` bytes and every texel of every
            // part lies inside it.
            unsafe {
                let mut data = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut data)).unwrap();
                let bytes = data.cast::<u8>();
                for (index, f) in laid.footprints.iter().enumerate() {
                    for z in 0..f.Footprint.Depth {
                        for y in 0..laid.rows[index] {
                            for x in 0..f.Footprint.Width {
                                let texel = texel(index, x, y + z * laid.rows[index]);
                                bytes
                                    .add(at(f, laid.rows[index], x, y, z))
                                    .cast::<u32>()
                                    .write_unaligned(texel);
                            }
                        }
                    }
                }
                upload.Unmap(0, None);
            }
            let (written, read) = (rig.texture(&of_written), rig.texture(&of_read));
            // SAFETY: an open list; the textures and buffers outlive the run.
            unsafe {
                for (index, f) in laid.footprints.iter().enumerate() {
                    rig.list.CopyTextureRegion(
                        &part(&written, index),
                        0,
                        0,
                        0,
                        &place(&upload, f),
                        None,
                    );
                }
                rig.list.ResourceBarrier(&[transition(
                    &written,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                // The copy of `alias`, texture to texture.
                for index in 0..laid.footprints.len() {
                    rig.list.CopyTextureRegion(
                        &part(&read, index),
                        0,
                        0,
                        0,
                        &part(&written, index),
                        None,
                    );
                }
                rig.list.ResourceBarrier(&[transition(
                    &read,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                for (index, f) in read_laid.footprints.iter().enumerate() {
                    rig.list.CopyTextureRegion(
                        &place(&back, f),
                        0,
                        0,
                        0,
                        &part(&read, index),
                        None,
                    );
                }
            }
            rig.run("the copies");
            let mut texels = 0u64;
            let mut wrong: Option<(usize, u32, u32, u32, u32)> = None;
            // SAFETY: as above, of the buffer read back.
            unsafe {
                let mut data = std::ptr::null_mut();
                back.Map(0, None, Some(&mut data)).unwrap();
                let bytes = data.cast::<u8>().cast_const();
                for (index, f) in read_laid.footprints.iter().enumerate() {
                    for z in 0..f.Footprint.Depth {
                        for y in 0..read_laid.rows[index] {
                            for x in 0..f.Footprint.Width {
                                let got = bytes
                                    .add(at(f, read_laid.rows[index], x, y, z))
                                    .cast::<u32>()
                                    .read_unaligned();
                                let want = texel(index, x, y + z * read_laid.rows[index]);
                                texels += 1;
                                if got != want && wrong.is_none() {
                                    wrong = Some((index, x, y, got, want));
                                }
                            }
                        }
                    }
                }
                back.Unmap(0, None);
            }
            assert!(
                wrong.is_none(),
                "a texel arrived changed (part, x, y, got, want): {wrong:x?}"
            );
            eprintln!(
                "{texels} texels of {} parts arrived as written ({size:?}, {levels} levels)",
                laid.footprints.len()
            );
        }
    }

    /// The views of a run of the island that the frame's pass copies into
    /// (AO15a's log, "a view placed in the memory of a texture the host
    /// writes"): width, height, levels, layers, and how many of them.
    const VIEWS: [(u64, u32, u16, u16, u32); 20] = [
        (2560, 1440, 1, 1, 11),
        (1280, 720, 1, 1, 8),
        (80, 45, 1, 1, 7),
        (960, 540, 1, 1, 5),
        (128, 128, 1, 1, 3),
        (768, 192, 1, 1, 2),
        (640, 360, 1, 1, 2),
        (320, 180, 1, 1, 2),
        (2304, 576, 1, 1, 2),
        (2048, 512, 1, 1, 2),
        (2048, 456, 4, 1, 2),
        (192, 108, 1, 1, 2),
        (160, 90, 1, 1, 2),
        (1280, 320, 1, 1, 2),
        (128, 128, 1, 6, 2),
        (64, 64, 1, 6, 1),
        (40, 23, 1, 1, 1),
        (32, 32, 1, 1, 1),
        (2048, 456, 1, 1, 1),
        (2048, 2048, 1, 1, 1),
    ];

    /// A tool, no game needed: what the card takes for one frame's copies
    /// into those views, texture to texture and through a buffer as before.
    /// `DILIH_ALIAS_TEST_CARD=1 cargo test -p dilih-gpu --lib -- --ignored
    /// alias_copies_timed --nocapture --test-threads=1`
    #[test]
    #[ignore = "a tool: times a frame's alias copies on the card (DILIH_ALIAS_TEST_CARD=1)"]
    fn alias_copies_timed_texture_to_texture_and_through_a_buffer() {
        if !on_the_card() {
            eprintln!("DILIH_ALIAS_TEST_CARD=1 not set: not run");
            return;
        }
        let Some(mut rig) = Rig::new(true, false) else {
            eprintln!("no device: not run");
            return;
        };
        struct Pair {
            written: ID3D12Resource,
            read: ID3D12Resource,
            through: ID3D12Resource,
            of_written: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
            of_read: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
        }
        let mut pairs = Vec::new();
        let (mut texels, mut largest) = (0u64, 0u64);
        for (width, height, levels, layers, count) in VIEWS {
            for _ in 0..count {
                let flat = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
                let of_written = desc(
                    flat,
                    (width, height, layers),
                    levels,
                    DXGI_FORMAT_R32_UINT,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                );
                let of_read = desc(
                    flat,
                    (width, height, layers),
                    levels,
                    DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
                    D3D12_RESOURCE_FLAG_NONE,
                );
                let (laid, read_laid) = (rig.laid(&of_written), rig.laid(&of_read));
                assert_eq!(laid.total, read_laid.total);
                texels += laid
                    .footprints
                    .iter()
                    .map(|f| u64::from(f.Footprint.Width) * u64::from(f.Footprint.Height))
                    .sum::<u64>();
                largest = largest.max(laid.total);
                pairs.push(Pair {
                    written: rig.texture(&of_written),
                    read: rig.texture(&of_read),
                    through: rig.buffer(
                        D3D12_HEAP_TYPE_DEFAULT,
                        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COMMON,
                        laid.total,
                    ),
                    of_written: laid.footprints,
                    of_read: read_laid.footprints,
                });
            }
        }
        // Something in every written texture, from one upload buffer.
        let fill = rig.buffer(
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            largest,
        );
        // SAFETY: the buffer is `largest` bytes, a multiple of four or the
        // rest left alone; an open list and live resources.
        unsafe {
            let mut data = std::ptr::null_mut();
            fill.Map(0, None, Some(&mut data)).unwrap();
            let words = data.cast::<u32>();
            for i in 0..(largest / 4) as usize {
                words
                    .add(i)
                    .write_unaligned((i as u32).wrapping_mul(0x9E37_79B9).rotate_left(11));
            }
            fill.Unmap(0, None);
            for p in &pairs {
                for (index, f) in p.of_written.iter().enumerate() {
                    rig.list.CopyTextureRegion(
                        &part(&p.written, index),
                        0,
                        0,
                        0,
                        &place(&fill, f),
                        None,
                    );
                }
                rig.list.ResourceBarrier(&[transition(
                    &p.written,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
            }
        }
        rig.run("the written textures filled");
        let mut heap: Option<ID3D12QueryHeap> = None;
        // SAFETY: plain object creation.
        unsafe {
            rig.device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: 3,
                        NodeMask: 0,
                    },
                    &mut heap,
                )
                .unwrap();
        }
        let heap = heap.unwrap();
        let stamps = rig.buffer(
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
            24,
        );
        // SAFETY: a plain query.
        let ticks = unsafe { rig.queue.GetTimestampFrequency().unwrap() } as f64;
        // The copies of `alias`, each way.
        let straight = |list: &ID3D12GraphicsCommandList| {
            for p in &pairs {
                for index in 0..p.of_written.len() {
                    // SAFETY: an open list and live textures in the copy states.
                    unsafe {
                        list.CopyTextureRegion(
                            &part(&p.read, index),
                            0,
                            0,
                            0,
                            &part(&p.written, index),
                            None,
                        )
                    };
                }
            }
        };
        let through = |list: &ID3D12GraphicsCommandList| {
            let (common, read, written) = (
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            for p in &pairs {
                // SAFETY: an open list and live resources; the buffer is as
                // big as the footprints and rests in the common state.
                unsafe {
                    list.ResourceBarrier(&[transition(&p.through, common, written)]);
                    for (index, f) in p.of_written.iter().enumerate() {
                        list.CopyTextureRegion(
                            &place(&p.through, f),
                            0,
                            0,
                            0,
                            &part(&p.written, index),
                            None,
                        );
                    }
                    list.ResourceBarrier(&[transition(&p.through, written, read)]);
                    for (index, f) in p.of_read.iter().enumerate() {
                        list.CopyTextureRegion(
                            &part(&p.read, index),
                            0,
                            0,
                            0,
                            &place(&p.through, f),
                            None,
                        );
                    }
                    list.ResourceBarrier(&[transition(&p.through, read, common)]);
                }
            }
        };
        const ROUNDS: usize = 41;
        let (mut direct_ms, mut through_ms) = (Vec::new(), Vec::new());
        for round in 0..ROUNDS {
            // In turns, so that neither always follows the other.
            let straight_first = round % 2 == 0;
            // SAFETY: an open list, our heap and read-back buffer.
            unsafe {
                rig.list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                if straight_first {
                    straight(&rig.list)
                } else {
                    through(&rig.list)
                }
                rig.list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                if straight_first {
                    through(&rig.list)
                } else {
                    straight(&rig.list)
                }
                rig.list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 2);
                rig.list
                    .ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 3, &stamps, 0);
            }
            rig.run("a frame's copies, both ways");
            let mut at = [0u64; 3];
            // SAFETY: the buffer holds the three stamps resolved above.
            unsafe {
                let mut data = std::ptr::null_mut();
                stamps.Map(0, None, Some(&mut data)).unwrap();
                for (i, t) in at.iter_mut().enumerate() {
                    *t = data.cast::<u64>().add(i).read_unaligned();
                }
                stamps.Unmap(0, None);
            }
            let ms = |from: u64, to: u64| to.saturating_sub(from) as f64 * 1000.0 / ticks;
            let (first, second) = (ms(at[0], at[1]), ms(at[1], at[2]));
            // (The first round makes the card's memory for all of it.)
            if round > 0 {
                let (d, t) = if straight_first {
                    (first, second)
                } else {
                    (second, first)
                };
                direct_ms.push(d);
                through_ms.push(t);
            }
        }
        let middle = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            (v[v.len() / 2], v[0], v[v.len() - 1])
        };
        let ((d, d_least, d_most), (t, t_least, t_most)) =
            (middle(&mut direct_ms), middle(&mut through_ms));
        eprintln!(
            "{} views, {:.1} MB of texels a frame, {} rounds on the card: texture to texture {d:.3} ms (least {d_least:.3}, most {d_most:.3}), \
             through a buffer {t:.3} ms (least {t_least:.3}, most {t_most:.3}); {:.3} ms less a frame",
            pairs.len(),
            texels as f64 * 4.0 / 1e6,
            ROUNDS - 1,
            t - d
        );
    }
}
