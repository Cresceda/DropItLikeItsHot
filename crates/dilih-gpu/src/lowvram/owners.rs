//! One line every 5 s that says who holds the PC's memory and the card's, together
//! (`DILIH_MEMORY_OWNERS`, on by default; `=0` off; info, `dilih_gpu::lowvram::owners`).
//!
//! The memory line (`crate::memline`) says what holds the commit and the line of the video
//! memory book (`crate::host::vidbook`) what holds the card, each by its own counters, and
//! neither says what the other means for it: every allocation of ours on the card, and every
//! one shared with it, is commit of this process too (the memory map of run AO15a: 15.4 GB
//! of write-combined allocations committed, one per texture block, target and buffer pool,
//! 4.3 GB of them in memory). A run that fills a 16 GB card to its line has spent 16 GB of
//! the PC's commit doing so, and on a 32 GB PC that, not the card, is what runs out.
//!
//! The line: the process's commit and what the PC has left; the commit by owner (video
//! memory of ours, and from the last walk of the address space, when the frame log walks
//! it, the title's heaps, the process heap and the rest: the driver's own memory and other
//! private allocations); what of the video memory lies in the PC's RAM (buffer copies, upload
//! memory by what it is for, parked textures); the card by owner, with what the textures'
//! blocks hold free, the textures the host writes and how much of them lies several to one
//! title address (which the console holds once), the ray-tracing structures as asked for and
//! as the card gives them, and what is not ours; and what the commit guard
//! ([`super::guard`]) has done.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use crate::host::vidbook::{self, Pool};

const MB: u64 = 1 << 20;
/// Milliseconds between two lines.
const EVERY_MS: u64 = 5_000;

/// `DILIH_MEMORY_OWNERS`: on unless `0`.
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_MEMORY_OWNERS"))
}

/// Of host copies of `sizes` bytes that lie at one title address, the bytes past the largest:
/// the console holds one memory there, as big as the largest.
pub(crate) fn past_the_largest(sizes: &[u64]) -> u64 {
    sizes.iter().sum::<u64>() - sizes.iter().copied().max().unwrap_or(0)
}

/// What is left of `whole` after `parts`.
fn rest(whole: u64, parts: &[u64]) -> u64 {
    whole.saturating_sub(parts.iter().sum())
}

/// The line's figures, in bytes where a size.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Figures {
    /// The process's commit and working set, then the PC's free RAM and commit left.
    pub(crate) process: [u64; 4],
    /// The page files: what they can still grow by, their size now and their most; and
    /// whether the floors count that room (`DILIH_COMMIT_GROWABLE`).
    pub(crate) pagefile: ([u64; 3], bool),
    /// The last walk of the address space: committed bytes of the title's heaps, of the
    /// process heap and of all other private memory (write-combined too), then its age in
    /// seconds. `None`: none yet.
    pub(crate) walk: Option<[u64; 4]>,
    /// Ours in the process heap: shader containers, translations, the pipeline library's file.
    pub(crate) heap: [u64; 3],
    /// Placed textures: how many, their records' bytes; made at another one's address, made
    /// inside another, and the title memory placed again that way since the start.
    pub(crate) placed: [u64; 5],
    /// Host lists alive.
    pub(crate) lists: u64,
    /// The card's budget and use, then the PC's shared with it.
    pub(crate) video: [u64; 4],
    /// Ours in the PC's memory: buffer copies, upload, parked textures, read-back, title
    /// memory in place.
    pub(crate) pc: [u64; 5],
    /// Windows of title memory and how many (wherever they lie).
    pub(crate) windows: [u64; 2],
    /// Of the upload memory: staging blocks, send buffers and their spare part, list scratch
    /// and its spare part, texture staging buffers.
    pub(crate) upload: [u64; 6],
    /// Of the rest of the upload memory: list scratch the book counts outside the lists and
    /// their spare pool (chunks let go that descriptor slots or retirements still hold, chunks
    /// made ahead), and descriptor tables' bytes.
    pub(crate) other: [u64; 2],
    /// Ours meant for the card: texture blocks and heaps, textures of their own, targets,
    /// buffers the CPU maps, card buffers, the heap's mirror, other, and the heaps under the
    /// card's images of title memory.
    pub(crate) card: [u64; 8],
    /// The texture blocks, the page heaps, what both hold free, and the copies of textures
    /// the title fills.
    pub(crate) textures: [u64; 4],
    /// Textures the host writes: how many have a copy, its bytes, and the bytes past the
    /// largest at each title address several lie at.
    pub(crate) written: [u64; 3],
    /// Ray tracing: structures as the book counts them (bytes asked), scratch, spare leases;
    /// then as the card gives them, the spare bound, and the spare bytes let go as idle.
    /// `rt[3]` 0: no native ray tracing.
    pub(crate) rt: [u64; 6],
    /// The commit guard: its floor, whether it is on, times on, copies let go and their
    /// bytes, copies kept as their title memory was not all mapped.
    pub(crate) guard: (u64, bool, [u64; 4]),
}

/// The line.
pub(crate) fn text(f: &Figures) -> String {
    let mb = |b: u64| b / MB;
    let [commit, working, free, left] = f.process;
    let ours_card: u64 = f.card.iter().sum::<u64>() + f.rt[..3].iter().sum::<u64>();
    let ours_pc: u64 = f.pc.iter().sum();
    let video = ours_card + ours_pc;
    let ram = match f.walk {
        Some([title, heap, private, age]) => format!(
            "the title's heaps {}, the driver's and other private memory {}, the process heap {} (as walked {age} s ago)",
            mb(title),
            mb(private.saturating_sub(video)),
            mb(heap),
        ),
        None => format!(
            "the title's heaps, the driver's memory and the process heap {} between them (each with the frame log's memory map, \
             DILIH_FRAME_LOG)",
            mb(commit.saturating_sub(video)),
        ),
    };
    let u = &f.upload;
    let c = &f.card;
    let rt = if f.rt[3] == 0 && f.rt[..3].iter().all(|&b| b == 0) {
        "ray tracing 0".to_owned()
    } else {
        format!(
            "ray tracing {} (structures {} asked and {} as the card gives them, scratch {}, spare {} of {} kept, {} let go idle)",
            mb(f.rt[..3].iter().sum()),
            mb(f.rt[0]),
            mb(f.rt[3]),
            mb(f.rt[1]),
            mb(f.rt[2]),
            mb(f.rt[4]),
            mb(f.rt[5]),
        )
    };
    let (floor, guard_on, g) = f.guard;
    let guard = if floor == 0 {
        "off".to_owned()
    } else {
        format!(
            "{}, on {} times, {} copies {} MB let go, {} kept as their title memory was not all mapped",
            if guard_on { "on" } else { "resting" },
            g[0],
            g[1],
            mb(g[2]),
            g[3],
        )
    };
    format!(
        "memory by owner (DILIH_MEMORY_OWNERS, every 5 s), MB: RAM: {} committed, {} of the PC's commit left, the page files {} \
         of at most {} with room to grow by {} ({} by the floors, DILIH_COMMIT_GROWABLE), working set {}, {} free; the commit \
         by owner: video memory {} (ours on the card {} and shared with it {}: each is commit too), {ram}; of \
         ours in the process heap: shader containers {}, translations {}, the pipeline library's files {} (mapped files: no commit, not in the process heap), the records of {} placed textures \
         {} ({} made at another's address and {} inside another, {} MB of title memory placed again since the start), {} host \
         lists; shared with the card, in the PC's RAM: buffer copies {} (windows of title memory, {} in {}, lie there and on \
         the card), upload {} (staging blocks {}, send buffers {} of them spare {}, list scratch {} of it spare {}, texture \
         staging {}, other {} (list scratch let go that descriptor slots or retirements still hold, or made ahead, {}; \
         descriptors {})), parked textures {}, read-back {}, title memory in place {}; VRAM: the card {} of {} ({} %), \
         shared {} of {}; the card by owner: textures {} (blocks {}, page heaps {}, {} free inside, the title's copies {}, \
         textures of their own {}), targets {} ({} textures the host writes, {} MB, {} of it past the largest where several lie \
         at one title address), buffers the CPU maps {}, card buffers {}, {rt}, heap mirror {}, title-memory mirrors {}, other \
         {}, not ours {}; commit guard (DILIH_COMMIT_ROOM_MB={}): {guard}",
        mb(commit),
        mb(left),
        mb(f.pagefile.0[1]),
        mb(f.pagefile.0[2]),
        mb(f.pagefile.0[0]),
        if f.pagefile.1 { "counted" } else { "not counted" },
        mb(working),
        mb(free),
        mb(video),
        mb(ours_card),
        mb(ours_pc),
        mb(f.heap[0]),
        mb(f.heap[1]),
        mb(f.heap[2]),
        f.placed[0],
        mb(f.placed[1]),
        f.placed[2],
        f.placed[3],
        mb(f.placed[4]),
        f.lists,
        mb(f.pc[0]),
        mb(f.windows[0]),
        f.windows[1],
        mb(f.pc[1]),
        mb(u[0]),
        mb(u[1]),
        mb(u[2]),
        mb(u[3]),
        mb(u[4]),
        mb(u[5]),
        mb(rest(f.pc[1], &[u[0], u[1], u[3], u[5]])),
        mb(f.other[0]),
        mb(f.other[1]),
        mb(f.pc[2]),
        mb(f.pc[3]),
        mb(f.pc[4]),
        mb(f.video[1]),
        mb(f.video[0]),
        (f.video[1] * 100).checked_div(f.video[0]).unwrap_or(0),
        mb(f.video[3]),
        mb(f.video[2]),
        mb(c[0] + c[1]),
        mb(f.textures[0]),
        mb(f.textures[1]),
        mb(f.textures[2]),
        mb(f.textures[3]),
        mb(c[1]),
        mb(c[2]),
        f.written[0],
        mb(f.written[1]),
        mb(f.written[2]),
        mb(c[3]),
        mb(c[4]),
        mb(c[5]),
        mb(c[7]),
        mb(c[6]),
        mb(f.video[1].saturating_sub(ours_card)),
        floor / MB,
    )
}

/// The figures now. `video`: the card's budget and use, then the shared memory's.
fn figures(video: [u64; 4]) -> Figures {
    let (working, commit) = crate::memline::process_memory();
    let (free, left) = crate::residency::system_free().unwrap_or((0, 0));
    let pool = vidbook::pool_bytes;
    let copies = crate::shadow::memory();
    let staged = crate::texture::memory();
    let [blocks, heaps, _, staging] = crate::pool::census();
    let send = crate::host::send_meter();
    let alive: [u64; 8] = std::array::from_fn(|i| crate::host::ALIVE[i].load(Relaxed));
    let kept = crate::pipeline::kept();
    let placed = crate::resource::placed_memory();
    let over = crate::resource::placed_overlaps();
    let now = crate::host::now_ms();
    let walk = crate::holders::last_walk().map(|(k, at)| [k[0], k[3], k[4] + k[5] + k[6] + k[7], now.saturating_sub(at) / 1000]);
    let rt_real = crate::hwrt::memory_figures().map_or(0, |f| f[0]);
    let spare = crate::hwrt::spare_figures().unwrap_or([0; 4]);
    let (floor, guard_on, g) = super::guard::figures();
    Figures {
        process: [commit, working, free, left],
        pagefile: (super::pagefile::figures(), super::pagefile::on()),
        walk,
        heap: [kept[1], kept[3], kept[4]],
        placed: [placed[0], placed[1], over[0], over[1], over[2]],
        lists: alive[0],
        video,
        pc: [pool(Pool::PcCopies), pool(Pool::Upload), pool(Pool::ParkedTextures), pool(Pool::Readback), pool(Pool::InPlace)],
        windows: [copies[3], copies[2]],
        upload: [staging, send[1], send[3], alive[2], alive[4], staged[1]],
        other: {
            let up = vidbook::kinds::now()[Pool::Upload as usize];
            [up[vidbook::Kind::Scratch as usize].saturating_sub(alive[2]), up[vidbook::Kind::Descriptors as usize]]
        },
        card: [
            pool(Pool::TextureBlocks),
            pool(Pool::Textures),
            pool(Pool::Targets),
            pool(Pool::MappedCard),
            pool(Pool::CardBuffers),
            pool(Pool::HeapMirror),
            pool(Pool::OtherLocal),
            pool(Pool::Mirror),
        ],
        textures: [blocks, heaps, crate::pool::texture_room(), crate::resource::KINDS[1].load(Relaxed)],
        written: crate::resource::written_copies(),
        rt: [pool(Pool::RtStructures), pool(Pool::RtScratch), pool(Pool::RtSpare), rt_real, spare[1], spare[3]],
        guard: (floor, guard_on, [g[0], g[2], g[3], g[4]]),
    }
}

/// When the last line was made (ms; 0: none yet), and whether one is being made.
static LAST: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);

/// Once a second, from the host's sweep: every 5 s the line, made on a thread of its own
/// (it takes the pools' locks one after the other and writes to the log). `video`:
/// `Host::video_memory`.
pub(crate) fn tick(video: Option<[u64; 4]>) {
    if !on() || !tracing::enabled!(tracing::Level::INFO) {
        return;
    }
    let Some(video) = video else { return };
    let now = crate::host::now_ms().max(1);
    let last = LAST.load(Relaxed);
    if (last != 0 && now < last + EVERY_MS) || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    if BUSY.swap(true, Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new().name("dilih-memory-owners".into()).spawn(move || {
        // (`crate::sharedlean`) The shared-memory switches' figures, behind the line.
        let (kept, refused) = crate::shadow::windows_bar_figures();
        let plain = (crate::shadow::plain::usable(), crate::shadow::plain::alive());
        let lean = crate::sharedlean::text(crate::sharedlean::lean(), kept, refused, plain);
        tracing::info!(
            "{}; {lean}; {}; {}",
            text(&figures(video)),
            crate::holders::who::out_text(),
            crate::resource::superseded_line()
        );
        crate::shadow::sideages::tick();
        crate::shadow::fileback_line();
        BUSY.store(false, Relaxed);
    });
    if spawned.is_err() {
        BUSY.store(false, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run AO15a's last lines, as one (the page files' and the guard's figures are made up:
    /// that run had neither).
    fn run() -> Figures {
        Figures {
            process: [30_023 * MB, 12_977 * MB, 1_206 * MB, 1_260 * MB],
            pagefile: ([9_000 * MB, 34_304 * MB, 49_152 * MB], false),
            walk: Some([4_815 * MB, 1_824 * MB, 22_858 * MB, 12]),
            heap: [188 * MB, 223 * MB, 0],
            placed: [85_247, 24 * MB, 44_445, 21_091, 14_879 * MB],
            lists: 1_447,
            video: [14_754 * MB, 13_954 * MB, 15_412 * MB, 3_978 * MB],
            pc: [2_268 * MB, 894 * MB, 0, 0, 0],
            windows: [3_901 * MB, 2_534],
            upload: [128 * MB, 120 * MB, 120 * MB, 180 * MB, 58 * MB, 70 * MB],
            other: [350 * MB, 24 * MB],
            card: [5_376 * MB, 0, 2_756 * MB, 2_567 * MB, 1_497 * MB, 174 * MB, 0, 0],
            textures: [1_792 * MB, 3_584 * MB, 320 * MB, 5_030 * MB],
            written: [722, 2_439 * MB, 310 * MB],
            rt: [508 * MB, 85 * MB, 179 * MB, 640 * MB, 256 * MB, 0],
            guard: (2_048 * MB, true, [3, 1_234, 1_800 * MB, 56]),
        }
    }

    #[test]
    fn the_line_says_both_memories_by_owner() {
        let line = text(&run());
        assert!(line.starts_with("memory by owner (DILIH_MEMORY_OWNERS, every 5 s), MB: RAM: 30023 committed, 1260 of the PC's commit left, the page files 34304 of at most 49152 with room to grow by 9000 (not counted by the floors, DILIH_COMMIT_GROWABLE), working set 12977, 1206 free;"), "{line}");
        // Ours on the card: 12,370 MB of pools and 772 of ray tracing; in the PC's memory 3,162.
        assert!(line.contains("video memory 16304 (ours on the card 13142 and shared with it 3162: each is commit too)"), "{line}");
        // The walk's private memory less the video memory is the driver's and the rest.
        assert!(line.contains("the title's heaps 4815, the driver's and other private memory 6554, the process heap 1824 (as walked 12 s ago)"), "{line}");
        assert!(line.contains("shader containers 188, translations 223, the pipeline library's files 0 (mapped files: no commit, not in the process heap), the records of 85247 placed textures 24 (44445 made at another's address and 21091 inside another, 14879 MB of title memory placed again since the start), 1447 host lists"), "{line}");
        assert!(line.contains("buffer copies 2268 (windows of title memory, 3901 in 2534, lie there and on the card)"), "{line}");
        // Upload memory no counter names: 894 less 128, 120, 180 and 70.
        assert!(line.contains("upload 894 (staging blocks 128, send buffers 120 of them spare 120, list scratch 180 of it spare 58, texture staging 70, other 396 (list scratch let go that descriptor slots or retirements still hold, or made ahead, 350; descriptors 24))"), "{line}");
        assert!(line.contains("VRAM: the card 13954 of 14754 (94 %), shared 3978 of 15412"), "{line}");
        assert!(line.contains("textures 5376 (blocks 1792, page heaps 3584, 320 free inside, the title's copies 5030, textures of their own 0)"), "{line}");
        assert!(line.contains("targets 2756 (722 textures the host writes, 2439 MB, 310 of it past the largest where several lie at one title address)"), "{line}");
        assert!(line.contains("ray tracing 772 (structures 508 asked and 640 as the card gives them, scratch 85, spare 179 of 256 kept, 0 let go idle)"), "{line}");
        assert!(line.contains("heap mirror 174, title-memory mirrors 0, other 0, not ours 812"), "{line}");
        assert!(line.ends_with("commit guard (DILIH_COMMIT_ROOM_MB=2048): on, on 3 times, 1234 copies 1800 MB let go, 56 kept as their title memory was not all mapped"), "{line}");
    }

    #[test]
    fn without_a_walk_or_ray_tracing_or_the_guard_the_line_says_so() {
        let f = Figures { walk: None, rt: [0; 6], guard: (0, false, [0; 4]), pagefile: ([0, 16_384 * MB, 16_384 * MB], true), ..run() };
        let line = text(&f);
        // A page file of a fixed size: no room, counted or not.
        assert!(line.contains("the page files 16384 of at most 16384 with room to grow by 0 (counted by the floors, DILIH_COMMIT_GROWABLE)"), "{line}");
        // 30,023 MB less the 15,532 of video memory left without ray tracing.
        assert!(line.contains("the title's heaps, the driver's memory and the process heap 14491 between them (each with the frame log's memory map, DILIH_FRAME_LOG)"), "{line}");
        assert!(line.contains("card buffers 1497, ray tracing 0, heap mirror 174"), "{line}");
        // The images of title memory are ours on the card: counted there, not as "not ours".
        let mirrored = Figures { card: [5_376 * MB, 0, 2_756 * MB, 2_567 * MB, 1_497 * MB, 174 * MB, 0, 300 * MB], ..run() };
        let with_mirrors = text(&mirrored);
        assert!(with_mirrors.contains("(ours on the card 13442 and shared with it 3162: each is commit too)"), "{with_mirrors}");
        assert!(with_mirrors.contains("heap mirror 174, title-memory mirrors 300, other 0, not ours 512"), "{with_mirrors}");
        assert!(line.ends_with("commit guard (DILIH_COMMIT_ROOM_MB=0): off"), "{line}");
        // Nothing known of the card: no division by nothing.
        assert!(text(&Figures::default()).contains("VRAM: the card 0 of 0 (0 %)"));
    }

    #[test]
    fn several_targets_at_one_address_count_past_the_largest() {
        assert_eq!(past_the_largest(&[]), 0);
        assert_eq!(past_the_largest(&[30]), 0);
        assert_eq!(past_the_largest(&[30, 15, 15]), 30);
        assert_eq!(past_the_largest(&[15, 30]), 15);
        assert_eq!(rest(894, &[128, 120, 180, 70]), 396);
        assert_eq!(rest(10, &[8, 8]), 0);
    }
}
