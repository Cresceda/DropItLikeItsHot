//! (`DILIH_PAGER_ARENA`) The streaming pager's five entry points, counted or
//! replaced by our allocator (`crate::pager`).
//!
//! Ported from larp (a VIctory fork), apps/larp/src/hooks.rs:436-470 (the
//! init), :472-489 (alloc, free, span), :491-622 (the read-back
//! destination) and :623-690 (the replacement, all or none), with its table
//! crates/larp-game/src/hooks.rs:1312-1360, GPL-3.0-or-later.
//!
//! - `DILIH_PAGER_ARENA=count`: nothing replaced; the five entries get a
//!   counting hook (`callhook::hook_entry`, bytes compared first) and a line
//!   every 5 s says what the arena would take over: calls a second, MB
//!   handed out and given back, what the init asked for.
//! - `DILIH_PAGER_ARENA=1`: the five are replaced whole: windows A and B
//!   become one write-watched arena whose pages are committed and decommitted,
//!   nothing mapped or unmapped. Armed only on the retail build
//!   (`RETAIL_BUILD`), with every entry's bytes the table's; any mismatch
//!   is said and nothing is changed: today's path stays.
//!
//! Build 1.0.2.1 only (RVAs from the preferred base 0x140000000).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use dilih_loader::callhook::{self, Regs};

/// An entry: its name, RVA and first bytes (whole instructions).
struct Entry {
    name: &'static str,
    rva: usize,
    prologue: &'static [u8],
}

/// `xmem_pager_init(window_size, pool_size)`: push r15, r14, r13, r12.
const INIT: Entry = Entry { name: "xmem_pager_init", rva: 0x01e6_c110, prologue: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54] };
/// `xmem_pager_alloc_resource_map(cmds, map) -> bool`: push r14, rsi, rdi, rbx.
const ALLOC: Entry = Entry { name: "xmem_pager_alloc_resource_map", rva: 0x0014_c640, prologue: &[0x41, 0x56, 0x56, 0x57, 0x53] };
/// `xmem_pager_free_resource_map(cmds, map)`: push r15, r14, r13.
const FREE: Entry = Entry { name: "xmem_pager_free_resource_map", rva: 0x04f8_ed40, prologue: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55] };
/// `xmem_pager_span_encode(address, size)`: push r14, rsi, rdi, rbx.
const SPAN: Entry = Entry { name: "xmem_pager_span_encode", rva: 0x04ff_d920, prologue: &[0x41, 0x56, 0x56, 0x57, 0x53] };
/// `xmem_readback_item_alloc_dest_q(item)`: push r15, r14, rsi, rdi, rbp, rbx.
const READBACK: Entry =
    Entry { name: "xmem_readback_item_alloc_dest_q", rva: 0x0097_99e0, prologue: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53] };
const ENTRIES: [&Entry; 5] = [&INIT, &ALLOC, &FREE, &SPAN, &READBACK];

/// The pager's globals: its lock and the title's lock functions, the pool's
/// counters and budgets, the prereserved window, the windows.
const LOCK: usize = 0x071b_fad8;
const LOCK_FN: usize = 0x0000_4b40;
const UNLOCK_FN: usize = 0x04d9_dab0;
const USED: usize = 0x098d_26d8;
const BUDGET: usize = 0x09c3_e060;
const STARVED: usize = 0x098d_26d0;
const PEAK: usize = 0x075d_db98;
const CATEGORIES: usize = 0x098d_26e0;
const PRERESERVED: usize = 0x071b_f970;
const PRERESERVED_SIZE: usize = 0x071b_f980;
const WINDOW_A: usize = 0x09e1_dac0;
const WINDOW_SIZE: usize = 0x09e1_dac8;
const WINDOW_B: usize = 0x09e1_dad0;

/// The title's functions the read-back destination calls (larp's `ReadbackCalls`).
const RB_SUBSTITUTE: usize = 0x0248_4b20;
const RB_BLOCKS: usize = 0x0515_1f10;
const RB_BITS: usize = 0x04d9_f3c0;
const RB_GETTER: usize = 0x0097_9bc0;
const RB_SET_GETTER: usize = 0x0019_c380;
const RB_COPY_WANTED: usize = 0x04f6_68f0;
const RB_NEW16: usize = 0x04f9_7130;
const RB_PLAIN_SIZE: usize = 0x0097_9820;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    Count,
    Arena,
}

fn mode() -> Mode {
    match std::env::var("DILIH_PAGER_ARENA").ok().as_deref().map(str::trim) {
        Some("count") => Mode::Count,
        Some("1") => Mode::Arena,
        _ => Mode::Off,
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);

/// Whether the arena replaced the pager (`DILIH_PAGER_ARENA=1`, armed).
pub fn armed() -> bool {
    ARMED.load(Relaxed) != 0
}

static ARMED: AtomicUsize = AtomicUsize::new(0);

/// Why the image's entries are not the table's: the first that differs.
///
/// # Safety
/// `base` is a mapped image holding every entry's bytes.
unsafe fn entries_differ(base: usize) -> Option<String> {
    ENTRIES.iter().find_map(|e| {
        // SAFETY: the caller's.
        let found = unsafe { std::slice::from_raw_parts((base + e.rva) as *const u8, e.prologue.len()) };
        (found != e.prologue).then(|| format!("{} at title+{:#x} is {found:02x?}, not {:02x?}", e.name, e.rva, e.prologue))
    })
}

/// Places the hooks `DILIH_PAGER_ARENA` asks for. `retail`: the image is the
/// retail build the table is for (`RETAIL_BUILD`).
///
/// # Safety
/// `base` is the title's mapped image, and no title code runs yet.
pub unsafe fn install(base: usize, retail: bool) {
    let mode = mode();
    if mode == Mode::Off {
        return;
    }
    if !retail {
        tracing::warn!("DILIH_PAGER_ARENA: not the retail build its table is for; nothing hooked, the pager stays the title's");
        return;
    }
    // SAFETY: the caller's.
    if let Some(why) = unsafe { entries_differ(base) } {
        tracing::warn!("DILIH_PAGER_ARENA: {why}; nothing hooked, the pager stays the title's");
        return;
    }
    BASE.store(base, Relaxed);
    let placed = match mode {
        // SAFETY: the caller's.
        Mode::Count => unsafe { count_hooks(base) },
        // SAFETY: the caller's.
        Mode::Arena => unsafe { replace(base) },
        Mode::Off => false,
    };
    if placed {
        let _ = std::thread::Builder::new().name("pager arena line".into()).spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(5));
                if mode == Mode::Count {
                    count_line(5.0);
                } else {
                    crate::pager::line(5.0);
                }
            }
        });
    }
}

// ---- DILIH_PAGER_ARENA=count ----

/// Calls a window: init, alloc, alloc refused, free, span, read-back; MB out; MB back.
const C_INIT: usize = 0;
const C_ALLOC: usize = 1;
const C_REFUSED: usize = 2;
const C_FREE: usize = 3;
const C_SPAN: usize = 4;
const C_READBACK: usize = 5;
const C_OUT: usize = 6;
const C_BACK: usize = 7;
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// Since the start: bytes handed out and given back; what the init asked (window, pool).
static TOTAL: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static AFTER: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Allocs under way on this thread: the return address, the bytes the map asks.
    static TAKEN: std::cell::RefCell<Vec<(u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The bytes of a map's chunks as the title's pager hands them out (blocks
/// on 64 KiB, small chunks on 4 KiB).
///
/// # Safety
/// `map` is a live resource map.
unsafe fn map_bytes(map: *const u8) -> u64 {
    // SAFETY: the map's header and chunks.
    unsafe {
        let n = usize::from(map.read()) + usize::from(map.add(1).read());
        (0..n)
            .map(|i| {
                let s = map.add(16 + 24 * i + 16).cast::<u64>().read_unaligned();
                if s < 61442 { s.div_ceil(4096).max(1) * 4096 } else { s.wrapping_add(0xFFFF) & !0xFFFF }
            })
            .fold(0u64, u64::wrapping_add)
    }
}

/// Whether `map` may be read as a map (canonical, non-null).
fn map_ok(map: u64) -> bool {
    map >= 0x1_0000 && map >> 47 == 0
}

unsafe extern "C" fn init_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    let (window, pool) = unsafe { ((*regs).rcx, (*regs).rdx) };
    COUNTS[C_INIT].fetch_add(1, Relaxed);
    TOTAL[2].store(window, Relaxed);
    TOTAL[3].store(pool, Relaxed);
}

unsafe extern "C" fn alloc_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers; `ret` is the return address.
    let regs = unsafe { &mut *regs };
    // SAFETY: the title's map, alive for the call.
    let bytes = if map_ok(regs.rdx) { unsafe { map_bytes(regs.rdx as *const u8) } } else { 0 };
    TAKEN.with(|t| t.borrow_mut().push((regs.ret, bytes)));
    regs.ret = AFTER.load(Relaxed) as u64;
}

unsafe extern "C" fn alloc_returned(rax: u64, slot: *mut u64) {
    let Some((ret, bytes)) = TAKEN.with(|t| t.borrow_mut().pop()) else {
        std::process::abort();
    };
    // SAFETY: the stub's slot for the return address.
    unsafe { *slot = ret };
    if rax & 0xFF != 0 {
        COUNTS[C_ALLOC].fetch_add(1, Relaxed);
        COUNTS[C_OUT].fetch_add(bytes, Relaxed);
        TOTAL[0].fetch_add(bytes, Relaxed);
    } else {
        COUNTS[C_REFUSED].fetch_add(1, Relaxed);
    }
}

unsafe extern "C" fn free_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    let map = unsafe { (*regs).rdx };
    // SAFETY: the title's map, alive for the call.
    let bytes = if map_ok(map) { unsafe { map_bytes(map as *const u8) } } else { 0 };
    COUNTS[C_FREE].fetch_add(1, Relaxed);
    COUNTS[C_BACK].fetch_add(bytes, Relaxed);
    TOTAL[1].fetch_add(bytes, Relaxed);
}

unsafe extern "C" fn span_entered(_: *mut Regs) {
    COUNTS[C_SPAN].fetch_add(1, Relaxed);
}

unsafe extern "C" fn readback_entered(_: *mut Regs) {
    COUNTS[C_READBACK].fetch_add(1, Relaxed);
}

/// # Safety
/// As [`install`], the entries compared.
unsafe fn count_hooks(base: usize) -> bool {
    let Ok(after) = callhook::after_stub(alloc_returned) else {
        tracing::warn!("DILIH_PAGER_ARENA=count: no stub; nothing counted");
        return false;
    };
    AFTER.store(after, Relaxed);
    let hooks: [(&Entry, callhook::Before); 5] =
        [(&INIT, init_entered), (&ALLOC, alloc_entered), (&FREE, free_entered), (&SPAN, span_entered), (&READBACK, readback_entered)];
    let mut placed = 0;
    for (e, before) in hooks {
        // SAFETY: the caller's; `hook_entry` compares the bytes again.
        match unsafe { callhook::hook_entry(base + e.rva, e.prologue, before) } {
            Ok(()) => placed += 1,
            Err(err) => tracing::warn!(error = %err, "DILIH_PAGER_ARENA=count: {} not hooked; not counted", e.name),
        }
    }
    tracing::info!(placed, "DILIH_PAGER_ARENA=count: the pager's entries counted, nothing replaced (all five entries are the table's bytes)");
    placed != 0
}

fn count_line(secs: f64) {
    let c: [f64; 8] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / secs);
    let mb = |b: f64| b / 1048576.0;
    let live = TOTAL[0].load(Relaxed).saturating_sub(TOTAL[1].load(Relaxed)) >> 20;
    tracing::info!(
        "DILIH_PAGER_ARENA=count, a second: would replace {:.1} map hand-outs ({:.1} MB; {:.2} refused), {:.1} map releases ({:.1} MB), \
         {:.1} span encodes, {:.1} read-back destinations; held now by those counts {live} MB; init calls since the start {} \
         (window {} MB, pool {} MB: the arena would reserve the window and commit only what is held; the pool's pages would not be made)",
        c[C_ALLOC],
        mb(c[C_OUT]),
        c[C_REFUSED],
        c[C_FREE],
        mb(c[C_BACK]),
        c[C_SPAN],
        c[C_READBACK],
        u64::from(TOTAL[2].load(Relaxed) != 0),
        TOTAL[2].load(Relaxed) >> 20,
        TOTAL[3].load(Relaxed) >> 20,
    );
}

// ---- DILIH_PAGER_ARENA=1 ----

/// # Safety
/// As [`install`], the entries compared.
unsafe fn replace(base: usize) -> bool {
    crate::pager::install(crate::pager::Title {
        lock: base + LOCK,
        lock_fn: base + LOCK_FN,
        unlock_fn: base + UNLOCK_FN,
        used: base + USED,
        budget: base + BUDGET,
        starved: base + STARVED,
        peak: base + PEAK,
        categories: base + CATEGORIES,
    });
    let with: [(&Entry, usize); 5] = [
        (&INIT, pager_init as *const () as usize),
        (&ALLOC, pager_alloc_map as *const () as usize),
        (&FREE, pager_free_map as *const () as usize),
        (&SPAN, pager_span_encode as *const () as usize),
        (&READBACK, readback_dest as *const () as usize),
    ];
    let mut done: Vec<&Entry> = Vec::new();
    for (e, to) in with {
        // SAFETY: the caller's; `replace_entry` compares the bytes again.
        if let Err(err) = unsafe { callhook::replace_entry(base + e.rva, e.prologue, to) } {
            // Half replaced, hand-outs and releases would go to two allocators: the replaced go back.
            for d in done {
                // SAFETY: as above; our jump is there, the prologue goes back over it.
                let ours = unsafe { std::slice::from_raw_parts((base + d.rva) as *const u8, d.prologue.len()) }.to_vec();
                // SAFETY: as above.
                if let Err(e) = unsafe { callhook::patch_bytes(base + d.rva, &ours, d.prologue) } {
                    tracing::error!(error = %e, "DILIH_PAGER_ARENA: {} could not be put back; the run is not sound", d.name);
                }
            }
            tracing::warn!(error = %err, "DILIH_PAGER_ARENA: {} not replaced; nothing is, the pager stays the title's", e.name);
            return false;
        }
        done.push(e);
    }
    ARMED.store(1, Relaxed);
    tracing::info!("DILIH_PAGER_ARENA=1: the pager's init, map hand-out and release, span encode and read-back destination replaced");
    true
}

fn at(rva: usize) -> usize {
    BASE.load(Relaxed) + rva
}

/// In place of `xmem_pager_init(window_size, pool_size)`: an arena of the
/// window's size (the prereserved window's, which overrides the argument as
/// in the title's code) in the window's address range (XMem flags 0x21),
/// published as both windows; no pool, no pool view, no queue. 0 if the
/// windows are set already or the arena cannot be reserved.
extern "system" fn pager_init(window_size: u64, _pool_size: u64) -> u64 {
    // SAFETY: the title's globals, eight bytes each, in its mapped image.
    let read = |rva: usize| unsafe { (at(rva) as *const u64).read_volatile() };
    if read(WINDOW_A) != 0 {
        return 0;
    }
    let (pre, pre_size) = (read(PRERESERVED), read(PRERESERVED_SIZE));
    let size = if pre != 0 && pre_size != 0 { pre_size } else { window_size } as usize;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_READWRITE: u32 = 4;
    let arena = crate::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if arena.is_null() {
        tracing::error!(size, "DILIH_PAGER_ARENA: the arena could not be reserved; the pager's windows stay unset");
        return 0;
    }
    crate::pager::open(arena as usize, size);
    // SAFETY: the title's globals, as above; no title thread reads them before the init returns.
    unsafe {
        (at(WINDOW_SIZE) as *mut u64).write_volatile(size as u64);
        (at(WINDOW_B) as *mut u64).write_volatile(arena as u64);
        (at(WINDOW_A) as *mut u64).write_volatile(arena as u64);
    }
    1
}

extern "system" fn pager_alloc_map(_cmds: usize, map: *mut u8) -> u64 {
    // SAFETY: the title's resource map, alive for the call.
    u64::from(unsafe { crate::pager::alloc_map(map) })
}

extern "system" fn pager_free_map(_cmds: usize, map: *mut u8) {
    // SAFETY: as above.
    unsafe { crate::pager::free_map(map) }
}

/// No span of pool pages: every storage read names its destination by address.
extern "system" fn pager_span_encode(_address: u64, _size: u64) -> u64 {
    0
}

/// The title's functions [`readback_dest_with`] calls.
struct Calls {
    substitute: extern "system" fn(u32) -> u32,
    blocks: extern "system" fn(u32, u32, u32) -> u32,
    bits: extern "system" fn(u32) -> u32,
    getter: extern "system" fn(*mut u8) -> usize,
    set_getter: extern "system" fn(*mut u8, usize),
    copy_wanted: extern "system" fn(usize, u8) -> u64,
    new16: extern "system" fn(u64) -> u64,
    plain_size: extern "system" fn(*mut u8) -> u32,
}

/// In place of `xmem_readback_item_alloc_dest_q(item)`.
extern "system" fn readback_dest(item: *mut u8) -> u64 {
    // SAFETY: the title's functions at their RVAs in this build, with the
    // signatures read in their disassembly (larp's table).
    let calls = unsafe {
        Calls {
            substitute: std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(RB_SUBSTITUTE)),
            blocks: std::mem::transmute::<usize, extern "system" fn(u32, u32, u32) -> u32>(at(RB_BLOCKS)),
            bits: std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(RB_BITS)),
            getter: std::mem::transmute::<usize, extern "system" fn(*mut u8) -> usize>(at(RB_GETTER)),
            set_getter: std::mem::transmute::<usize, extern "system" fn(*mut u8, usize)>(at(RB_SET_GETTER)),
            copy_wanted: std::mem::transmute::<usize, extern "system" fn(usize, u8) -> u64>(at(RB_COPY_WANTED)),
            new16: std::mem::transmute::<usize, extern "system" fn(u64) -> u64>(at(RB_NEW16)),
            plain_size: std::mem::transmute::<usize, extern "system" fn(*mut u8) -> u32>(at(RB_PLAIN_SIZE)),
        }
    };
    // SAFETY: the item the title passed, alive for the call.
    unsafe { readback_dest_with(item, &calls) }
}

/// Sizes a read-back item and says where the CPU reads the texture, as the
/// title's does, with two differences: the copy into a block of the general
/// heap is made whenever `tex_readback_copy_wanted_q` says so (the title's
/// test that window A is not window B is gone: they are one arena, and they
/// differed whenever this ran before), and the texture's address is taken as
/// it is (the title moves one in window B into window A, which is the same
/// arena). larp's branch for textures its card writes (`copyback`) is not
/// ported: such an item reads as it does today.
///
/// The item: +8 its descriptor (width +8, height +0xA, depth +0xC, dimension
/// +0xE, format +0xF), +0x18 the CPU's source, +0x24 the size, +0x30 the
/// texture, +0x40 the mip (8 bytes), +0x48 the kind, +0x50 the copy's
/// destination, +0x58 the row pitch. The texture: +8 the count, +0xC the
/// stride (low 12 bits), +0xE the bind flags, +0x10 the memory flags, +0x18
/// the memory, +0x20 the resource, +0x30 the attribute list, +0x38 its
/// descriptor, whose byte +0xC (+0x44) holds the flags.
///
/// # Safety
/// `item` is the title's read-back item and its texture, alive for the call.
unsafe fn readback_dest_with(item: *mut u8, c: &Calls) -> u64 {
    // SAFETY: the caller's, at the offsets above.
    unsafe {
        let mut format = u32::from(item.add(0xF).read());
        if (format <= 0x37 && (0x0080_0100_0010_0000u64 >> format) & 1 != 0) || format == 0x76 {
            format = (c.substitute)(format);
            item.add(0xF).write(format as u8);
        }
        let texture = item.add(0x30).cast::<*mut u8>().read_unaligned();
        // Block-compressed formats: a row of blocks is four rows of pixels.
        let bc = (format.wrapping_sub(0x46) as u8) < 0xF || (format.wrapping_sub(0x5E) as u8) < 6 || (format.wrapping_sub(0x79) as u8) < 4;
        let shift = u32::from(bc) * 2;
        let width = (c.blocks)(u32::from(item.add(8).cast::<u16>().read_unaligned()), format, 0);
        let height = (c.blocks)(u32::from(item.add(0xA).cast::<u16>().read_unaligned()), format, 0);
        // Bits times width in bytes, on 256 bytes, at least 256.
        let row = ((c.bits)(format).wrapping_mul(width) >> ((shift ^ 3) & 31)).wrapping_add(0xFF) & 0xFFFF_FF00;
        let pitch = if row >= 0x101 { row } else { 0x100 };
        item.add(0x58).cast::<u32>().write_unaligned(pitch);
        let depth = if item.add(0xE).read() == 3 { u32::from(item.add(0xC).cast::<u16>().read_unaligned()) } else { 1 };
        item.add(0x24).cast::<u32>().write_unaligned(depth.wrapping_mul(height).wrapping_mul(pitch >> shift));
        item.add(0x50).cast::<u64>().write_unaligned(0);
        // The getter's block: the texture's descriptor (its first 14 bytes),
        // the memory flags' low two bits, the item's mip, the bind flags, the kind.
        let mut block = [0u64; 4];
        let b = block.as_mut_ptr().cast::<u8>();
        b.cast::<u64>().write_unaligned(texture.add(0x38).cast::<u64>().read_unaligned());
        b.add(6).cast::<u64>().write_unaligned(texture.add(0x3E).cast::<u64>().read_unaligned());
        b.add(0xE).write(texture.add(0x10).read() & 3);
        b.add(0x10).cast::<u64>().write_unaligned(item.add(0x40).cast::<u64>().read_unaligned());
        b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
        b.add(0x1C).write(item.add(0x48).read());
        (c.set_getter)(item, (c.getter)(b));
        let mut memory = texture.add(0x18).cast::<u64>().read_unaligned();
        if memory == 0 {
            // The resource's GPU address (its vtable's +88).
            let resource = texture.add(0x20).cast::<*mut usize>().read_unaligned();
            let vtable = resource.read() as *const usize;
            let gpu_address: extern "system" fn(*mut usize) -> u64 = std::mem::transmute(vtable.add(11).read());
            memory = gpu_address(resource);
        }
        let bytes = u32::from(texture.add(0xC).cast::<u16>().read_unaligned() & 0xFFF).wrapping_mul(texture.add(8).cast::<u32>().read_unaligned());
        if (c.copy_wanted)(texture.add(0x30).cast::<usize>().read_unaligned(), texture.add(0x44).read()) != 0 {
            memory = (c.new16)(u64::from(bytes));
            item.add(0x50).cast::<u64>().write_unaligned(memory);
        }
        item.add(0x18).cast::<u64>().write_unaligned(memory);
        let size = if bytes != 0 { bytes } else { (c.plain_size)(item.add(8)) };
        item.add(0x24).cast::<u32>().write_unaligned(size);
        u64::from(size)
    }
}

#[cfg(test)]
#[path = "pagerhooks_tests.rs"]
mod tests;
