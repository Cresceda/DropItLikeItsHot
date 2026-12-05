//! GPU upload heaps for the pools the CPU only writes (`DILIH_GPU_UPLOAD=1`, read at the
//! start; off unless set): card memory the CPU maps (`D3D12_HEAP_TYPE_GPU_UPLOAD`, Resizable
//! BAR and a driver that offers it, any vendor) instead of upload memory in the PC's.
//!
//! What goes there, each written by the CPU and only read by the card:
//! - the lists' scratch (root constants, rebuilt tables' constants, rectangle vertices, the
//!   indirect clamp's job tables) and the one copy of write-combined title buffers shaders
//!   cannot write: `DILIH_REBAR`'s two parts (`crate::rebar`), which this switch turns on
//!   when `DILIH_REBAR` is not given;
//! - texture staging (the pool's blocks and the uploads' own buffers): the CPU detiles title
//!   memory into it (stores only: `Layout::detile` and the one sequential pass of
//!   `DILIH_DETILE_WB`, zeros for parts not the title's); the card copies it into the texture
//!   from its own memory instead of over the bus.
//!
//! Nothing of ours reads that memory (a read of the mapping crosses the bus uncached). What
//! the title might read back is what shaders write into a one-copy buffer: the 5 s line counts
//! it (`rebar`'s "left on the card"; it must stay 0).
//!
//! Without GPU upload heaps nothing changes (said once at the start by `crate::rebar`); with
//! the card past 80 % of its budget (`crate::rebar::card_room`) or the driver refusing, an ask
//! takes upload memory as without the switch, counted.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::Host;
use crate::host::vidbook::{Kind, Pool, kinds};
use crate::rebar::{C_ALIVE_BYTES, C_LEFT_BYTES, C_REFRESH_BYTES, C_REFUSED, COPIES, S_ALIVE_BYTES, S_BYTES, S_FELL_BACK, SCRATCH};

/// `DILIH_GPU_UPLOAD=1`, read once.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("DILIH_GPU_UPLOAD").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "DILIH_GPU_UPLOAD=1: list scratch, write-combined copies shaders cannot write and texture staging \
                 go to GPU upload heaps where the card offers them (the ReBAR line at the start says whether it does)"
            );
        }
        on
    })
}

/// Texture staging in card memory: bytes written since the last line, asks that fell back.
static STAGED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A texture staging buffer of `size` bytes in card memory the CPU maps, shaders and copies
/// only reading it. `None` with the switch off, no GPU upload heaps, no room on the card or
/// the driver refusing: the caller takes upload memory.
pub(crate) fn staging(host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    if !on() || !host.mapped_card_memory() {
        return None;
    }
    let made = crate::rebar::card_room(host.video_memory(), size).then(|| host.mapped_card_buffer(size, false)).flatten();
    if made.is_none() {
        STAGED[1].fetch_add(1, Relaxed);
    }
    made
}

/// A texture's staging of `bytes` in `buffer` was filled: counted if it lies in card memory.
// shortcut: counts the first fill of a staging only (refreshes of a kept staging rewrite it
// uncounted); count in `Staging::detile` if the line is used to judge re-uploads.
pub(crate) fn staged(buffer: &ID3D12Resource, bytes: u64) {
    if !on() {
        return;
    }
    let mut heap = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: a live committed buffer; writes `heap` only.
    if unsafe { buffer.GetHeapProperties(Some(&mut heap), None) }.is_ok() && heap.Type == D3D12_HEAP_TYPE_GPU_UPLOAD {
        STAGED[0].fetch_add(bytes, Relaxed);
    }
}

/// The line every 5 s over `frames` frames, before `crate::rebar::line` takes its counts.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let book = kinds::now();
    let card = |k: Kind| book[Pool::MappedCard as usize][k as usize];
    let figures = Figures {
        scratch: SCRATCH[S_BYTES].load(Relaxed),
        copies: COPIES[C_REFRESH_BYTES].load(Relaxed),
        staged: STAGED[0].swap(0, Relaxed),
        left: COPIES[C_LEFT_BYTES].load(Relaxed),
        alive: [
            SCRATCH[S_ALIVE_BYTES].load(Relaxed),
            COPIES[C_ALIVE_BYTES].load(Relaxed),
            card(Kind::StagingBlock) + card(Kind::TextureStaging),
        ],
        fell_back: [SCRATCH[S_FELL_BACK].load(Relaxed), COPIES[C_REFUSED].load(Relaxed), STAGED[1].swap(0, Relaxed)],
    };
    tracing::info!("{}", line_text(frames, &figures));
}

/// What [`line`] says: bytes over the interval, bytes alive now, asks that fell back.
struct Figures {
    scratch: u64,
    copies: u64,
    staged: u64,
    left: u64,
    /// Scratch, one copies, texture staging.
    alive: [u64; 3],
    /// Scratch, one copies, texture staging.
    fell_back: [u64; 3],
}

fn line_text(frames: f64, f: &Figures) -> String {
    let per = |b: u64| b as f64 / 1e6 / frames.max(1.0);
    let mb = |b: u64| b as f64 / 1e6;
    let [sa, ca, ta] = f.alive;
    let [sf, cf, tf] = f.fell_back;
    format!(
        "GPU upload heaps (DILIH_GPU_UPLOAD=1) per frame: {:.2} MB written straight to card memory (list scratch {:.2}, \
         write-combined copies {:.2}, texture staging {:.2}); copies avoided {:.2} MB (write-combined copies not sent up \
         on the card; texture staging still copied into its texture, card to card now); CPU reads of these pools: none \
         by our code, card writes left in one-copy buffers the title might read {:.2} MB (must be 0); card memory \
         they hold {:.0} MB (scratch {:.0}, copies {:.0}, staging {:.0}: the PC's memory they would have taken); asks \
         that fell back to the PC's memory since the last line: scratch {sf}, copies {cf}, staging {tf}",
        per(f.scratch + f.copies + f.staged),
        per(f.scratch),
        per(f.copies),
        per(f.staged),
        per(f.copies),
        per(f.left),
        mb(sa + ca + ta),
        mb(sa),
        mb(ca),
        mb(ta),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_is_per_frame() {
        let f = Figures {
            scratch: 700_000_000,
            copies: 200_000_000,
            staged: 300_000_000,
            left: 0,
            alive: [200_000_000, 100_000_000, 50_000_000],
            fell_back: [1, 2, 3],
        };
        let text = line_text(100.0, &f);
        assert!(text.contains("12.00 MB written straight to card memory (list scratch 7.00, write-combined copies 2.00, texture staging 3.00)"), "{text}");
        assert!(text.contains("copies avoided 2.00 MB"), "{text}");
        assert!(text.contains("title might read 0.00 MB"), "{text}");
        assert!(text.contains("hold 350 MB (scratch 200, copies 100, staging 50"), "{text}");
        assert!(text.contains("scratch 1, copies 2, staging 3"), "{text}");
        // No frames counted: no division by zero.
        assert!(line_text(0.0, &f).contains("1200.00 MB written"));
    }
}
