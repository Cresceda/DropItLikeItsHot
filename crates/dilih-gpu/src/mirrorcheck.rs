//! (`DILIH_MIRROR_CHECK=1`; off by default) A check of the card's images of title memory that
//! are kept by the write watch alone, with nothing per use: the pool mirror
//! (`crate::pool_mirror`) and the tiled image (`crate::tiled`).
//!
//! Every [`EVERY_MS`] a submission's upload is followed, in the same list (pool mirror) or on
//! the same queue (tiled image), by copies of up to [`SAMPLES`] 4 KiB pages of what it uses into
//! read-back memory; the title's bytes of the same pages are read at that moment. Once the card
//! has run them, the two are compared by 64-byte chunk. Pages that shaders may have written
//! (declared, ever) are not sampled: there the image is meant to differ.
//!
//! A page that differs is a *mismatch* unless the write watch's journal says its 64 KiB block
//! was written after the asking the upload went by (the title wrote it since: *raced*, the next
//! submission sends it). A mismatch means the image missed a write the kernel's dirty bits
//! should have told: the image must not be trusted (not on by default). The ten-second line
//! counts them, and the first mismatches are logged with their address.

use windows::Win32::Graphics::Direct3D12::*;

const PAGE: usize = 4096;
const CHUNK: usize = 64;
/// Pages sampled at once.
pub(crate) const SAMPLES: usize = 32;
/// How often.
const EVERY_MS: u64 = 2000;

/// Whether the check is on (`DILIH_MIRROR_CHECK=1`). Read once.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_MIRROR_CHECK").is_some_and(|v| v == "1"))
}

/// Up to `n` distinct 4 KiB pages of `spans` (start, end; any order), picked by a fixed
/// stream from `seed`, each one `ok` takes (page address), in address order.
pub(crate) fn pick_pages(spans: &[(usize, usize)], n: usize, seed: u64, ok: impl Fn(usize) -> bool) -> Vec<usize> {
    let pages: Vec<(usize, usize)> = spans
        .iter()
        .filter(|s| s.1 > s.0)
        .map(|&(a, e)| (a & !(PAGE - 1), e.next_multiple_of(PAGE)))
        .collect();
    let total: usize = pages.iter().map(|&(a, e)| (e - a) / PAGE).sum();
    let mut out: Vec<usize> = Vec::new();
    if total == 0 || n == 0 {
        return out;
    }
    let mut x = seed | 1;
    for _ in 0..n * 4 {
        if out.len() >= n {
            break;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let mut k = (x % total as u64) as usize;
        let page = pages.iter().find_map(|&(a, e)| {
            let here = (e - a) / PAGE;
            if k < here {
                Some(a + k * PAGE)
            } else {
                k -= here;
                None
            }
        });
        if let Some(p) = page
            && !out.contains(&p)
            && ok(p)
        {
            out.push(p);
        }
    }
    out.sort_unstable();
    out
}

/// How many 64-byte chunks of `a` and `b` (as long as each other) differ.
pub(crate) fn differing_chunks(a: &[u8], b: &[u8]) -> usize {
    a.chunks(CHUNK).zip(b.chunks(CHUNK)).filter(|(x, y)| x != y).count()
}

/// Copies in flight: the read-back memory, and the title's bytes of each page when they were
/// recorded.
struct Flight {
    fence: ID3D12Fence,
    value: u64,
    readback: ID3D12Resource,
    data: *const u8,
    /// (slot in the read-back memory, title page, the title's bytes then)
    samples: Vec<(usize, usize, Box<[u8; PAGE]>)>,
    /// the asking of the write watch the upload went by
    asking: u64,
}

/// One image's check.
pub(crate) struct Checker {
    name: &'static str,
    next_ms: u64,
    seed: u64,
    flights: Vec<Flight>,
    said: u32,
    /// pages compared, the same, mismatched and written since, from the start
    counts: [u64; 4],
}

impl Checker {
    pub(crate) const fn new(name: &'static str) -> Checker {
        Checker { name, next_ms: 0, seed: 0x9E37_79B9_7F4A_7C15, flights: Vec::new(), said: 0, counts: [0; 4] }
    }

    /// Whether a sample is due now (the check on, and [`EVERY_MS`] since the last one; at most
    /// two in flight).
    pub(crate) fn due(&mut self) -> bool {
        if !on() || self.flights.len() >= 2 {
            return false;
        }
        let now = crate::host::now_ms();
        if now < self.next_ms {
            return false;
        }
        self.next_ms = now + EVERY_MS;
        true
    }

    /// [`pick_pages`] with this check's stream.
    pub(crate) fn pick(&mut self, spans: &[(usize, usize)], ok: impl Fn(usize) -> bool) -> Vec<usize> {
        self.seed = self.seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        pick_pages(spans, SAMPLES, self.seed, ok)
    }

    /// Copies of `samples` (title page, the buffer holding it, the page's offset there) recorded
    /// into `list`, which the caller runs where `fence` reaches `value` after it; each buffer is
    /// readable as a copy source there. The title's bytes are read now. `asking`: the write
    /// watch's asking the upload before them went by.
    pub(crate) fn record(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        samples: &[(usize, ID3D12Resource, u64)],
        fence: &ID3D12Fence,
        value: u64,
        asking: u64,
    ) {
        if samples.is_empty() {
            return;
        }
        let bytes = (samples.len() * PAGE) as u64;
        let mut made: Option<ID3D12Resource> = None;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        // SAFETY: plain creation and mapping of a read-back buffer of ours.
        let data = unsafe {
            if device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut made,
                )
                .is_err()
            {
                return;
            }
            let Some(rb) = made.as_ref() else { return };
            let mut p = std::ptr::null_mut();
            if rb.Map(0, None, Some(&mut p)).is_err() {
                return;
            }
            p as *const u8
        };
        let Some(readback) = made else { return };
        let mut kept: Vec<(usize, usize, Box<[u8; PAGE]>)> = Vec::with_capacity(samples.len());
        for (slot, (page, buffer, offset)) in samples.iter().enumerate() {
            let mut cpu = Box::new([0u8; PAGE]);
            if !crate::host::read_into(*page as *const u8, &mut cpu[..]) {
                // (Its slot in the read-back memory stays unused.)
                continue;
            }
            // SAFETY: an open list of ours; live buffers; inside both.
            unsafe { list.CopyBufferRegion(&readback, (slot * PAGE) as u64, buffer, *offset, PAGE as u64) };
            kept.push((slot, *page, cpu));
        }
        self.flights.push(Flight { fence: fence.clone(), value, readback, data, samples: kept, asking });
    }

    /// The flights the card has run, compared (see the module's notes).
    pub(crate) fn land(&mut self) {
        let mut i = 0;
        while i < self.flights.len() {
            // SAFETY: a plain query.
            if unsafe { self.flights[i].fence.GetCompletedValue() } < self.flights[i].value {
                i += 1;
                continue;
            }
            let f = self.flights.swap_remove(i);
            self.compare(&f);
        }
    }

    fn compare(&mut self, f: &Flight) {
        let _ = &f.readback;
        for (slot, page, cpu) in &f.samples {
            let (slot, page) = (*slot, *page);
            // SAFETY: inside the read-back memory, which the card has filled.
            let gpu = unsafe { std::slice::from_raw_parts(f.data.add(slot * PAGE), PAGE) };
            self.counts[0] += 1;
            let differ = differing_chunks(&cpu[..], gpu);
            if differ == 0 {
                self.counts[1] += 1;
                continue;
            }
            let block = page & !(crate::watch::PAGE - 1);
            let later = crate::watch::writes(block, block + crate::watch::PAGE, false)
                .is_some_and(|(_, written)| written.iter().any(|&(_, at)| at > f.asking));
            if later {
                self.counts[3] += 1;
                continue;
            }
            self.counts[2] += 1;
            if self.said < 16 {
                self.said += 1;
                tracing::warn!(
                    page = format_args!("{page:#x}"),
                    chunks = differ,
                    asking = f.asking,
                    "DILIH_MIRROR_CHECK: {} holds bytes title memory does not, and the write watch tells no later write",
                    self.name
                );
            }
        }
    }
}

impl Checker {
    /// The check's part of its image's line (nothing when off).
    pub(crate) fn line(&self) -> String {
        if !on() {
            return String::new();
        }
        let c = self.counts;
        format!("; check (DILIH_MIRROR_CHECK): {} pages compared, {} the same, {} MISMATCHED, {} written since", c[0], c[1], c[2], c[3])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_picked_inside_the_spans_once_each() {
        let spans = [(0x10_0000, 0x10_4000), (0x20_1000, 0x20_3000)];
        let picked = pick_pages(&spans, 4, 7, |_| true);
        assert_eq!(picked.len(), 4);
        for p in &picked {
            assert!(p % PAGE == 0 && spans.iter().any(|&(a, e)| *p >= a && *p < e));
        }
        let mut d = picked.clone();
        d.dedup();
        assert_eq!(d, picked);
        // More asked than there are pages: each page at most once.
        let all = pick_pages(&spans, 100, 7, |_| true);
        assert!(all.len() <= 6);
        // What `ok` refuses is never picked; nothing to pick, nothing picked.
        assert!(pick_pages(&spans, 8, 9, |p| p >= 0x20_0000).iter().all(|&p| p >= 0x20_0000));
        assert!(pick_pages(&spans, 8, 9, |_| false).is_empty());
        assert!(pick_pages(&[], 8, 9, |_| true).is_empty());
        // The same stream, the same pages.
        assert_eq!(pick_pages(&spans, 3, 11, |_| true), pick_pages(&spans, 3, 11, |_| true));
    }

    #[test]
    fn differing_chunks_are_counted_by_64_bytes() {
        let a = vec![0u8; PAGE];
        let mut b = a.clone();
        assert_eq!(differing_chunks(&a, &b), 0);
        b[0] = 1;
        b[63] = 1;
        b[64] = 1;
        b[4095] = 9;
        assert_eq!(differing_chunks(&a, &b), 3);
    }
}
