//! (#163) The memory line of every build, with the frame log's five-second
//! lines (`DILIH_FRAME_LOG`, which the launcher's `-Diag` sets): the
//! process's commit, working set and the PC's free RAM, then what holds
//! the commit by owner, from counters every build keeps. The tester's
//! harness reads `memory: N MB committed`. The title's heaps and page pool,
//! views, the write-combined allocations and their holders are in the
//! memory map lines ([`crate::holders::log_memory_map`]), with every sixth
//! line.

/// The process's memory in bytes: in physical memory, and committed
/// (private bytes).
pub(crate) fn process_memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

/// The line: committed, working set and free RAM (bytes), then each owner
/// as (name, bytes, how many of it if counted).
fn text(private: u64, working: u64, free: u64, owners: &[(&str, u64, Option<u64>)], tail: &str) -> String {
    let owners: Vec<String> = owners
        .iter()
        .map(|(name, bytes, n)| match n {
            Some(n) => format!("{name} {} MB in {n}", bytes >> 20),
            None => format!("{name} {} MB", bytes >> 20),
        })
        .collect();
    format!(
        "memory: {} MB committed, working set {} MB, free RAM {} MB; by owner: {}{tail}",
        private >> 20,
        working >> 20,
        free >> 20,
        owners.join(", ")
    )
}

/// Logs the line (on the frame log's target, which `-Diag` lets through).
pub(crate) fn line() {
    use std::sync::atomic::Ordering::Relaxed;
    let (working, private) = process_memory();
    let free = crate::host::available_physical_ram().unwrap_or(0);
    let copies = crate::shadow::memory();
    let staged = crate::texture::memory();
    let [texture_mb, staging_mb] = crate::pool::memory();
    let blocks = crate::pool::staging_blocks();
    let send = crate::host::send_meter();
    let alive: [u64; 8] = std::array::from_fn(|i| crate::host::ALIVE[i].load(Relaxed));
    let kept = crate::pipeline::kept();
    let placed = crate::resource::placed_memory();
    let owners = [
        ("host copies of title memory (buffers' CPU sides and windows)", copies[1], Some(copies[0])),
        ("of them windows of title memory", copies[3], Some(copies[2])),
        ("snapshot pool", copies[5], Some(copies[4])),
        ("texture staging buffers", staged[1], Some(staged[0])),
        ("staging blocks", staging_mb << 20, Some(blocks[0])),
        ("texture blocks", texture_mb << 20, None),
        ("send buffers", send[1], Some(send[0])),
        ("of them spare", send[3], Some(send[2])),
        ("list scratch chunks", alive[2], Some(alive[1])),
        ("of them spare", alive[4], Some(alive[3])),
        ("lists' other upload buffers", alive[7], Some(alive[6])),
        ("shader containers", kept[1], Some(kept[0])),
        ("translations", kept[3], Some(kept[2])),
        ("the pipeline library's file", kept[4], None),
        ("placed textures (estimate)", placed[1], Some(placed[0])),
        ("placed raw descriptions (estimate)", placed[3], Some(placed[2])),
    ];
    let tail = format!(
        "; host lists {} alive ({} made); the title's heaps and pool, views, write-combined: the memory map lines (DILIH_MEMORY_MAP)",
        alive[0],
        crate::host::LISTS[0].load(Relaxed)
    );
    tracing::info!(target: "dilih_gpu::framelog", "{}", text(private, working, free, &owners, &tail));
    // (#170) The RAM plan's pools and switches.
    crate::memplan::line();
    // Diagnostics builds walk with their own memory lines (`crate::copystat`).
    #[cfg(not(feature = "diagnostics"))]
    crate::holders::walk_now_and_then();
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_harness_reads_the_commit() {
        let line = super::text(
            18_234 << 20,
            12 << 30,
            (4 << 30) + 5,
            &[("snapshot pool", 512 << 20, Some(4)), ("texture blocks", 3 << 20, None)],
            "; tail",
        );
        assert_eq!(
            line,
            "memory: 18234 MB committed, working set 12288 MB, free RAM 4096 MB; by owner: snapshot pool 512 MB in 4, texture blocks 3 MB; tail"
        );
    }
}
