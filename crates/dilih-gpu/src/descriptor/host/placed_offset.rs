//! One view of a whole host copy for every view of placed memory it holds, with the
//! view's place given to the shader (`DILIH_PLACED_OFFSET=1`, read once at the start, off
//! unless `1`; with it `DILIH_PLACED_OFFSET_VIEWS`, live: `1` unless set, `0`, `verify`).
//!
//! Why: the title places its per-draw buffers at addresses that move every frame, so a
//! view of one is another record every frame and a list makes a new host view for it
//! ([`super::make_twinned`] under `HostHeap::make_listed_in`). AO191: 12,396 of the 14,809
//! views new to their recording a frame are of placed memory; AO187: buffer views made for
//! lists cost 8.1 ms a frame of the translating threads' 115.8, 4.4 of it the driver's
//! `CreateShaderResourceView`.
//!
//! **What changes.** The translator (`dilih_shader::emit::placed_offset`, the first
//! variable: part of the translation and of the shader cache's key) makes every
//! raw read and write through a table's view add two words the host keeps per heap slot
//! (`PLACED_WORDS_AT`, behind the strides in the same buffer): the byte the title's view
//! begins at in the slot's view, and the title's view's bytes (reads past them give zeros,
//! stores are dropped, as the view of just those bytes does). Here, a list's slot for a
//! shader view of a placed buffer gets a copy of the one raw view of the buffer's whole
//! host copy ([`Whole`], made once a copy and kept with it) and those two words, and the
//! driver makes nothing.
//!
//! **Which views.** Exactly those [`super::buffer_srv`] would make a raw view of on the
//! copy [`crate::shadow::find`] gives ([`super::buffer_srv_desc`], the same code: raw
//! views and structured ones on 16 bytes of whole dwords), within
//! `PLACED_VIEW_BYTES` of the copy's start. The words are that view's first dword and its
//! dwords, times four. Everything else is made as before, with words of zero ("at 0, any
//! length"): typed views, views off their copy's elements (a copy of their own bytes),
//! unordered access views, views of resources, the title's own slots. Their counts are in
//! the line. So is every view with `DILIH_PLACED_OFFSET_VIEWS=0`.
//!
//! **`DILIH_PLACED_OFFSET_VIEWS=verify`** makes every view as before (words of zero) and, for each view the switch
//! would serve, checks that the copy's whole view exists and that the host address the
//! words give is the one the copy has for the title's address; differences are counted
//! and must be 0. The translation is the same under all three values, so a `0` or `verify`
//! segment shows what the translation alone costs the card and that it changes nothing.
//!
//! **Live.** A slot's view and its words are written together by the thread that owns the
//! slot, and a list's kept view holds both, so the second variable may change at any time.
//! Without the first at the start the translations read no words and this is off whatever
//! the second says.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS;

static MODE: crate::live::Switch = crate::live::Switch::new("DILIH_PLACED_OFFSET_VIEWS", mode_of);

pub(super) const OFF: u8 = 0;
pub(super) const ON: u8 = 1;
pub(super) const VERIFY: u8 = 2;

/// `DILIH_PLACED_OFFSET_VIEWS`' value: on unless set, `1` on, `verify`, anything else off.
fn mode_of(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        None | Some("1") => u64::from(ON),
        Some("verify") => u64::from(VERIFY),
        _ => u64::from(OFF),
    }
}

/// The mode now: off unless the translations read placed words.
pub(super) fn mode() -> u8 {
    #[cfg(test)]
    if let Some(mode) = TEST_MODE.with(std::cell::Cell::get) {
        return mode;
    }
    if dilih_shader::emit::placed_offset() { MODE.get() as u8 } else { OFF }
}

/// Whether view heaps keep placed words (the translations read them).
pub(crate) fn words_kept() -> bool {
    #[cfg(test)]
    if TEST_MODE.with(std::cell::Cell::get).is_some() {
        return true;
    }
    dilih_shader::emit::placed_offset()
}

#[cfg(test)]
thread_local! {
    /// [`mode`] for the tests of one thread (and [`words_kept`]: heaps it makes have the words).
    pub(crate) static TEST_MODE: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

/// The whole views kept at once: one a host copy that had a view served from it.
const SLOTS: u32 = 1 << 16;

/// The heap of the whole views, which the card does not see.
struct Store {
    heap: ID3D12DescriptorHeap,
    device: usize,
    start: usize,
    step: usize,
    next: u32,
    free: Vec<u32>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

/// The one raw view of a host copy from its first byte on: a descriptor of [`Store`], kept
/// by the copy and by every list view made from it, and its slot free again after the last.
pub(crate) struct Whole {
    slot: u32,
    at: usize,
    /// The bytes it shows.
    bytes: u64,
}

impl Whole {
    pub(super) fn at(&self) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.at }
    }
}

impl Drop for Whole {
    fn drop(&mut self) {
        if let Some(store) = STORE.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
            && store.start + self.slot as usize * store.step == self.at
        {
            store.free.push(self.slot);
        }
    }
}

/// The bytes of a copy of `width` bytes its whole view shows.
fn whole_bytes(width: u64) -> u64 {
    (width & !3).min(dilih_shader::emit::PLACED_VIEW_BYTES)
}

/// Makes the whole view of `buffer` (`width` bytes); `None` when the store is full or
/// there is no host.
fn make_whole(buffer: &ID3D12Resource, width: u64) -> Option<Arc<Whole>> {
    use windows::core::Interface;
    let bytes = whole_bytes(width);
    if bytes == 0 {
        return None;
    }
    let host = crate::host::host()?;
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let device = host.device.as_raw() as usize;
    if guard.as_ref().is_some_and(|s| s.device != device) {
        // Another device (tests): its descriptors are not this one's. Views kept from the
        // old store free nothing here ([`Whole::drop`] checks the place).
        *guard = None;
    }
    if guard.is_none() {
        // SAFETY: plain object creation.
        let (heap, step, start) = unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: SLOTS,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            (heap, step, start)
        };
        *guard = Some(Store { heap, device, start, step, next: 0, free: Vec::new() });
    }
    let store = guard.as_mut()?;
    let slot = match store.free.pop() {
        Some(slot) => slot,
        None if store.next < SLOTS => {
            store.next += 1;
            store.next - 1
        }
        None => {
            count(FULL);
            return None;
        }
    };
    let at = store.start + slot as usize * store.step;
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: (bytes / 4) as u32,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    };
    // SAFETY: a live buffer, a slot of the store's heap (alive: `store.heap`), a view inside the buffer.
    unsafe {
        debug_assert!(!store.heap.as_raw().is_null());
        host.device.CreateShaderResourceView(buffer, Some(&desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at });
    }
    count(WHOLES);
    Some(Arc::new(Whole { slot, at, bytes }))
}

/// A raw view of dwords `first..first + dwords` of a copy as placed words of the copy's
/// whole view of `shown` bytes: the byte it begins at and its bytes; `None` if the whole
/// view does not hold it.
pub(super) fn words_of(first: u64, dwords: u32, shown: u64) -> Option<(u32, u32)> {
    let base = first.checked_mul(4)?;
    let bytes = u64::from(dwords) * 4;
    (dwords > 0 && bytes <= u64::from(u32::MAX) && base.checked_add(bytes)? <= shown)
        .then(|| u32::try_from(base).ok().map(|base| (base, bytes as u32)))
        .flatten()
}

/// What a list's slot for a view served here needs.
pub(super) struct Served {
    pub(super) whole: Arc<Whole>,
    /// The placed words: the byte the title's view begins at, its bytes.
    pub(super) words: (u32, u32),
    pub(super) kept: ID3D12Resource,
}

/// The view `view`, new to a list, as its copy's whole view and placed words; `None`: made
/// as before (the switch off or `verify`, or not a view served here).
pub(super) fn listed(view: &super::View) -> Option<Served> {
    let mode = mode();
    if mode == OFF {
        return None;
    }
    const BUFFER: u32 = 1;
    let super::View::Placed(unordered, resource, desc) = view else {
        count(RESOURCE);
        return None;
    };
    if resource[0] != BUFFER || desc[1] != BUFFER || super::placed_texture(view).is_some() {
        count(TEXTURE);
        return None;
    }
    if *unordered {
        count(UNORDERED);
        return None;
    }
    let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let words: &[u32; 10] = desc[..10].try_into().ok()?;
    if len == 0 {
        count(REFUSED);
        return None;
    }
    let own = super::srv_desc(words);
    // SAFETY: a buffer view's union member.
    let asked = unsafe { own.Anonymous.Buffer };
    let typed = asked.StructureByteStride == 0 && asked.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 == 0;
    let start = address + asked.FirstElement * super::element_size(&own);
    let Some((shadow, host_desc, (first, dwords, _, raw, _))) = super::buffer_srv_desc(address, len, own) else {
        count(REFUSED);
        return None;
    };
    if !raw || host_desc.Format != DXGI_FORMAT_R32_TYPELESS {
        count(if typed { TYPED } else { OFF_ELEMENTS });
        return None;
    }
    // (A copy of the view's own bytes, `view_home`: not the copy `find` gave, whose bytes
    // there nothing keeps up to date for this view.)
    if shadow.offset_in(address).is_none() || shadow.offset(start) != first * 4 {
        count(OFF_ELEMENTS);
        return None;
    }
    let Some(whole) = shadow.whole(|| make_whole(&shadow.buffer, shadow.width())) else {
        count(NO_WHOLE);
        return None;
    };
    let Some(words) = words_of(first, dwords, whole.bytes) else {
        count(PAST);
        return None;
    };
    if mode == VERIFY {
        count(VERIFIED);
        // SAFETY: a live buffer.
        let from_words = unsafe { shadow.buffer.GetGPUVirtualAddress() } + u64::from(words.0);
        if from_words != shadow.gpu(start) || whole.bytes != whole_bytes(shadow.width()) {
            let n = DIFFERED.fetch_add(1, Relaxed);
            if n < 16 {
                tracing::error!(
                    address = format_args!("{start:#x}"),
                    from_words = format_args!("{from_words:#x}"),
                    copy_says = format_args!("{:#x}", shadow.gpu(start)),
                    "DILIH_PLACED_OFFSET=verify: the placed words give another host address than the copy"
                );
            }
        }
        return None;
    }
    count(SERVED);
    Some(Served { whole, words, kept: shadow.buffer.clone() })
}

const SERVED: usize = 0;
const VERIFIED: usize = 1;
const RESOURCE: usize = 2;
const TEXTURE: usize = 3;
const UNORDERED: usize = 4;
const TYPED: usize = 5;
const OFF_ELEMENTS: usize = 6;
const REFUSED: usize = 7;
const PAST: usize = 8;
const NO_WHOLE: usize = 9;
const WHOLES: usize = 10;
const FULL: usize = 11;
const N: usize = 12;

static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
/// `verify`'s differences since the start (must be 0).
static DIFFERED: AtomicU64 = AtomicU64::new(0);

fn count(what: usize) {
    COUNTS[what].fetch_add(1, Relaxed);
}

/// For tests: views served and verified since the counts were last taken, and verify's
/// differences since the start.
#[cfg(test)]
pub(crate) fn counts() -> (u64, u64, u64) {
    (COUNTS[SERVED].load(Relaxed), COUNTS[VERIFIED].load(Relaxed), DIFFERED.load(Relaxed))
}

/// The line's text for these per-frame counts.
fn text(mode: u8, c: [f64; N], differed: u64, unbased: u64) -> String {
    format!(
        "views of placed memory new to a list, per frame (DILIH_PLACED_OFFSET=1, DILIH_PLACED_OFFSET_VIEWS={}: live): {:.0} served from \
         their copy's whole view with placed words (no view made); verify: {:.0} checked ({differed} differences since the start: \
         must be 0); made as before: {:.0} typed, {:.0} off their copy's elements, {:.0} unordered, {:.0} the host refuses, \
         {:.0} past the whole view, {:.0} without a whole view ({:.0} the store full); other views new to a list: {:.0} of \
         resources, {:.0} of placed textures; {:.1} whole views made; {unbased} table buffer handles translated without the \
         words (must be 0)",
        match mode {
            ON => "1",
            VERIFY => "verify",
            _ => "0",
        },
        c[SERVED],
        c[VERIFIED],
        c[TYPED],
        c[OFF_ELEMENTS],
        c[UNORDERED],
        c[REFUSED],
        c[PAST],
        c[NO_WHOLE],
        c[FULL],
        c[RESOURCE],
        c[TEXTURE],
        c[WHOLES],
    )
}

/// The frame line (with the other frame lines of `dilih_gpu::list::thin`); nothing while
/// the translations read no placed words.
pub(crate) fn line(frames: f64) {
    if !dilih_shader::emit::placed_offset() {
        return;
    }
    let frames = frames.max(1.0);
    let c: [f64; N] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames);
    let unbased = dilih_shader::emit::PLACED_UNBASED.load(Relaxed);
    tracing::info!(target: "dilih_gpu::list::thin", "{}", text(MODE.get() as u8, c, DIFFERED.load(Relaxed), unbased));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_one_or_verify() {
        assert_eq!(mode_of(None), u64::from(ON));
        assert_eq!(mode_of(Some("0")), u64::from(OFF));
        assert_eq!(mode_of(Some("on")), u64::from(OFF));
        assert_eq!(mode_of(Some(" 1 ")), u64::from(ON));
        assert_eq!(mode_of(Some("verify")), u64::from(VERIFY));
    }

    /// The words are the raw view's first byte and its bytes, and only for a view the
    /// whole view holds.
    #[test]
    fn placed_words_are_the_raw_views_bytes() {
        assert_eq!(words_of(0, 1, 4), Some((0, 4)));
        assert_eq!(words_of(8, 4, 64), Some((32, 16)));
        assert_eq!(words_of(12, 4, 64), Some((48, 16)));
        assert_eq!(words_of(13, 4, 64), None, "its last dword past the whole view");
        assert_eq!(words_of(0, 0, 64), None, "no dwords");
        assert_eq!(words_of(1 << 30, 4, u64::MAX), None, "past 32 bits");
        let shown = dilih_shader::emit::PLACED_VIEW_BYTES;
        assert_eq!(words_of(shown / 4 - 4, 4, shown), Some(((shown - 16) as u32, 16)));
        assert_eq!(words_of(shown / 4 - 3, 4, shown), None);
        // What a store outside the title's view is sent to lies past every whole view.
        assert!(u64::from(dilih_shader::emit::PLACED_OUTSIDE) >= shown);
        assert_eq!(whole_bytes(4097), 4096);
        assert_eq!(whole_bytes(u64::MAX), shown);
    }

    #[test]
    fn the_line_names_every_count() {
        let c: [f64; N] = std::array::from_fn(|i| 100.0 + i as f64);
        let line = text(ON, c, 0, 0);
        assert!(line.contains("DILIH_PLACED_OFFSET_VIEWS=1"), "{line}");
        for i in 0..N {
            assert!(line.contains(&format!("{}", 100 + i)), "count {i}: {line}");
        }
        assert!(text(VERIFY, c, 3, 2).contains("3 differences"));
        assert!(text(VERIFY, c, 3, 2).contains("2 table buffer handles"));
    }
}
