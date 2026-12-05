use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

// The 1440p output and the title's FidelityFX path DLSS takes over.
#[cfg(windows)]
#[path = "native_1440p.rs"]
mod native_1440p;

#[cfg(any(windows, test))]
const SKIP_CPU_CHECK_ENV: &str = "DILIH_SKIP_CPU_CHECK";

/// Whether `DILIH_ALLOC` asks for another allocator than the system's heap, in a build that has
/// none (no `mimalloc` feature): any value but none, an empty one, `0` and `system`.
#[cfg(all(any(windows, test), not(feature = "mimalloc")))]
fn allocator_asked_for(value: Option<&str>) -> bool {
    value.is_some_and(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "system"))
}

#[cfg(any(windows, test))]
fn skip_cpu_check(value: Option<&str>) -> bool {
    value == Some("1")
}

#[cfg(any(windows, test))]
fn check_cpu_features_with(has_avx2: bool, skip_env: Option<&str>) -> Result<()> {
    if has_avx2 || skip_cpu_check(skip_env) {
        return Ok(());
    }
    anyhow::bail!(
        "this CPU does not support AVX2, which Xbox Series titles require; \
         set {SKIP_CPU_CHECK_ENV}=1 to bypass this check (for example under CPU emulation such as Intel SDE)"
    );
}

/// `DILIH_THREADS_AUTO=1` reaches the storage workers through their own
/// switch, `DILIH_DSTORAGE_WORKERS`, set to the budget's count when it is not
/// set already, until `dstorage::worker_count` asks
/// `dilih_core::cpu_budget::pick(Pool::Storage, ..)` itself (then this goes).
#[cfg(windows)]
fn storage_by_budget() {
    use dilih_core::cpu_budget::{Budget, Pool, auto, this_pc};
    if auto() && std::env::var_os("DILIH_DSTORAGE_WORKERS").is_none() {
        let workers = Budget::of(this_pc()).threads(Pool::Storage);
        // SAFETY: at the start, before the title, Streamline or any of our
        // pools run: no other thread reads the environment yet.
        unsafe { std::env::set_var("DILIH_DSTORAGE_WORKERS", workers.to_string()) };
        println!("threads        storage workers {workers} by the budget (DILIH_THREADS_AUTO=1)");
    }
}

/// Pre-flight check before executing title code: Xbox Series binaries are
/// compiled for Zen 2 and require AVX2.
#[cfg(windows)]
fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    let skip = std::env::var(SKIP_CPU_CHECK_ENV).ok();
    check_cpu_features_with(has_avx2, skip.as_deref())
}

#[cfg(windows)]
pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
) -> Result<()> {
    use std::sync::Arc;
    use dilih_hle::{HleResolver, HostPolicy};
    use dilih_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    println!("dilih        {}", env!("DILIH_COMMIT"));
    // Our pools' sizes on this PC (`DILIH_THREADS_AUTO`, `dilih_core::cpu_budget`).
    let threads = dilih_core::cpu_budget::log_line();
    println!("threads        {threads}");
    if execute {
        storage_by_budget();
    }
    // The steps before the title runs, timed for the start line (`Laps`).
    let mut laps = Laps::new();
    dilih_hle::menu::set_build(env!("DILIH_COMMIT"));
    if execute {
        check_cpu_features()?;
    }
    // Said before the title runs (the launcher says them too, `dilih checks`): desktop memory
    // under its sticks' speed (`DILIH_RAM_CHECK`), missing or damaged archives
    // (`DILIH_ARCHIVE_CHECK`). Neither stops the start.
    if execute {
        let _ = dilih_gpu::ramspeed::below_rating();
        for line in crate::checks::archive_notices(exe.parent().unwrap_or(Path::new("."))) {
            println!("archives       {line}");
        }
    }
    // A title that relaunched itself: the old process must be gone first.
    dilih_hle::modules::lifecycle::wait_for_previous();
    let cfg = dilih_core::Config::load()?;
    // DLSS and frame generation (`DILIH_DLSS`, `DILIH_FRAMEGEN`): Streamline
    // is loaded before anything of the title or the host GPU, and fails soft;
    // only if it offers one of them does the title render through its
    // FidelityFX path, which DLSS takes over (`native_1440p::prepare_upscaler`).
    let asked = dilih_hle::streamline::Asked::from_env().map_err(anyhow::Error::msg)?;
    let available = dilih_hle::streamline::init(&asked);
    // `DILIH_FSR_PATH=1`: the title's FidelityFX path at DILIH_DLSS_MODE's
    // scale with its own FidelityFX upscaling (no Streamline): DLSS's
    // comparison, and on Series X what that path alone looks like.
    // DLSS asked for on a PC without an NVIDIA card (Streamline is then not
    // loaded): the same path on the Series X profile (`DILIH_FSR_PATH=0`: not).
    let fsr_instead = !asked.series_s && dilih_hle::streamline::vendor::fsr_instead(asked.dlss, available.dlss);
    if fsr_instead {
        println!("upscaling      no NVIDIA card: the title's own FidelityFX in place of DLSS (DILIH_FSR_PATH=0: not)");
    }
    let fsr_path = fsr_instead || std::env::var_os("DILIH_FSR_PATH").is_some_and(|v| v == "1");
    let upscaler = (available.dlss || available.framegen || fsr_path).then_some(asked.mode);
    if fsr_path && !asked.any() {
        println!("upscaling      the title's own FidelityFX at the {} scale (DILIH_FSR_PATH=1)", asked.mode.name());
    }
    if asked.any() {
        println!(
            "upscaling      DLSS {}, frame generation {}{}",
            if available.dlss { "on" } else if asked.dlss { "asked, not available" } else { "off" },
            if available.framegen { "on" } else if asked.framegen { "asked, not available" } else { "off" },
            upscaler.map(|m| format!(", scene at the {} scale ({})", m.name(), m.scale())).unwrap_or_default()
        );
    }
    laps.lap("settings and upscaler");
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    laps.lap("executable read");
    let mut prepared = dilih_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    match dilih_game::identify(&hash) {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }

    // A 1440p output instead of the Series X's 4K one (`native_1440p`): the
    // patched image goes to a folder of its own, beside the stock one. On
    // Series S the output size goes into the title's settings instead, so a
    // Series S image differs from a Series X one: its folder ends in `-s`.
    let render_1080p = std::env::var("DILIH_RENDER_1080P").as_deref() == Ok("1");
    let native_1440p = render_1080p || std::env::var("DILIH_NATIVE_1440P").as_deref() == Ok("1");
    let images = if native_1440p {
        let series_s = matches!(console, Console::SeriesS);
        let profile = if series_s { "-s" } else { "" };
        if upscaler.is_some() && render_1080p {
            println!("display        DILIH_RENDER_1080P is left out: DILIH_DLSS_MODE sets the scene's size");
        }
        let (w, h) = native_1440p::prepare(&mut prepared, render_1080p && upscaler.is_none(), series_s)?;
        // SAFETY: nothing else runs yet; the title and the display mode list
        // read these later. Series S keeps the stock 4K mode: its output
        // comes from its settings (`native_1440p::prepare`).
        unsafe {
            if !series_s {
                std::env::set_var("DILIH_DISPLAY_MODE", format!("{}x{}", native_1440p::WIDTH, native_1440p::HEIGHT));
            }
            std::env::set_var("DILIH_NATIVE_1440P", "1");
        }
        match upscaler.map(|mode| (mode, native_1440p::prepare_upscaler(&mut prepared, mode))) {
            Some((mode, Ok(()))) => {
                let [rw, rh] = mode.render_size([native_1440p::WIDTH, native_1440p::HEIGHT]);
                println!(
                    "display        {}x{} SDR, scene {rw}x{rh} through the title's FidelityFX path ({})",
                    native_1440p::WIDTH,
                    native_1440p::HEIGHT,
                    mode.name()
                );
                cfg.cache_subdir(&format!("images/native-1440p-upscaler-{}-sdr{profile}", mode.name()))?
            }
            other => {
                if let Some((_, Err(e))) = other {
                    println!("upscaling      the title's FidelityFX path was not patched in: {e:#}");
                }
                println!("display        {}x{} SDR, scene {w}x{h}", native_1440p::WIDTH, native_1440p::HEIGHT);
                let scene = if render_1080p { "1080p-to-1440p" } else { "native-1440p" };
                cfg.cache_subdir(&format!("images/{scene}-sdr{profile}"))?
            }
        }
    } else if let Some(mode) = upscaler {
        match native_1440p::prepare_upscaler(&mut prepared, mode) {
            Ok(()) => {
                println!("display        the title's output, scene at {} of it through its FidelityFX path ({})", mode.scale(), mode.name());
                cfg.cache_subdir(&format!("images/upscaler-{}", mode.name()))?
            }
            Err(e) => {
                println!("upscaling      the title's FidelityFX path was not patched in: {e:#}");
                cfg.cache_subdir("images")?
            }
        }
    } else {
        cfg.cache_subdir("images")?
    };
    dilih_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    laps.lap("prepared and patched");
    let image = dilih_loader::load(&prepared, &images)?;
    laps.lap("mapped");
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: run 65's memory map).
    let image_name = prepared.file_name();
    drop(prepared);
    drop(original);
    dilih_hle::runtime::set_main_image(image.base());
    dilih_hle::runtime::set_image_path(image.base(), exe);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = dilih_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    dilih_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    dilih_hle::modules::files::mount_at('T', &temp);
    dilih_hle::runtime::set_title(dilih_hle::runtime::Title { storage, ..title });
    dilih_hle::console::set(match console {
        Console::SeriesX => dilih_hle::console::Console::SeriesX,
        Console::SeriesS => dilih_hle::console::Console::SeriesS,
    });
    println!("console        {}", dilih_hle::console::current().name());
    // A build with the `mimalloc` feature says which allocator serves (`DILIH_ALLOC=mimalloc` chooses
    // mimalloc). A build without it has the system's heap and no such switch: said if the switch is set, so
    // that a run which asks for mimalloc is not taken for one that has it.
    #[cfg(feature = "mimalloc")]
    println!("allocator      {}", dilih_hle::heap_switch::name());
    #[cfg(not(feature = "mimalloc"))]
    if allocator_asked_for(std::env::var("DILIH_ALLOC").ok().as_deref()) {
        println!(
            "allocator      the system's heap: DILIH_ALLOC is set, but this build has no mimalloc in it (cargo feature `mimalloc`)"
        );
    }
    let dlls = dilih_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    laps.lap("title DLLs mapped");
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        dilih_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }
    let imported: Vec<&str> = image
        .info()
        .imports
        .iter()
        .map(|m| m.dll.as_str())
        .collect();
    let mapped: Vec<&str> = dlls.iter().map(|(name, _)| name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &wanted);
    if !absent.is_empty() {
        let message = format!(
            "{} not in {}, and neither the host nor DILIH provides {}: the package is \
             incomplete; copy every file of the package next to the executable",
            absent.join(", "),
            title_dir.display(),
            if absent.len() == 1 { "it" } else { "them" },
        );
        println!("missing dlls   {message}");
        // None of their imports can be bound, so the title stops at its first
        // call into one (the title, at +0x2237178 during
        // System Init, #930) with nothing saying why. Stubs only if asked for.
        if execute && matches!(unimplemented, Unimplemented::Trap) {
            anyhow::bail!(
                "the title's own DLLs are missing: {message} (`--unimplemented zero` runs it anyway)"
            );
        }
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    // The title's FidelityFX calls go through ours when DLSS or frame
    // generation is on (bound as before otherwise).
    let interposed = dilih_hle::modules::fidelityfx::Interpose { inner: &with_dlls };
    // (#127, `DILIH_DXR_DECODE`) The title's calls of its ray-tracing structure builder go
    // through ours, which builds the host's bottom levels beside the builder's.
    let interposed = BuilderWatch(&interposed);
    show(&exe_name, image.bind_imports(&interposed, policy)?);
    laps.lap("imports bound");
    if execute {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, and nothing of it has run yet.
        unsafe { dilih_loader::write_sites::apply_asked(&image_name, image.base(), size) };
        // The title's engine settings asked for (DILIH_LOD_SCALE, DILIH_SMALL_CULL,
        // DILIH_VEHICLE_LOD_BIAS, DILIH_LOW_SHADOWS, DILIH_LOW_VOLUMETRIC, DILIH_TITLE_ASYNC_COMPUTE_OFF; each off without it),
        // each site compared byte for byte first: another build of the title is left alone.
        // SAFETY: the image stays mapped, and nothing of it has run yet.
        unsafe { dilih_loader::engine::apply_asked(image.base(), size) };
        // The graphics heap's shape, for `DILIH_HEAP_TWIN` (on by default; with `=0` nothing
        // changes). The heap is recognised by its exact allocation type and size.
        let heap = dilih_game::graphics::GRAPHICS_HEAP;
        dilih_hle::heap_twin_layout(heap.total, heap.prefix, heap.kind);
        // `DILIH_CBV_ALIGN` with `DILIH_HEAP_TWIN` (both on by default; `=0` turns each off): the title's transient-pool
        // constant buffers placed at 256 bytes, so they bind where it writes them. Each site is
        // compared byte for byte first and left alone if it differs.
        if dilih_hle::cbv_align_on() {
            use dilih_loader::site_patch::{Patched, Site, write};
            let sites = dilih_game::graphics::CBV_POOL_SITES;
            let mut done = 0;
            for s in sites {
                let site = Site { at: s.rva as usize, what: s.name, bytes: s.expect };
                // SAFETY: the image stays mapped, and nothing of it has run yet.
                match unsafe { write(image.base(), size, &site, s.write) } {
                    Patched::Done => done += 1,
                    other => println!("constants      {} (+{:#x}) left as it is: {other:?}", s.name, s.rva),
                }
            }
            println!("constants      at 256 bytes (DILIH_CBV_ALIGN): {done} of {} pool sites", sites.len());
        }
    }
    // Descriptor heap hooks (DILIH_HEAP_HOOKS=1): every store of the title's
    // into its view heap goes through our view of its pages and notes its
    // slots, so a round of the heaps' records reads those slots and no others
    // (`dilih-gpu`'s `heap_hooks`). All of them or none: a site whose bytes
    // differ leaves the title as it is, and says which.
    #[cfg(windows)]
    if execute && dilih_hle::heap_hooks::on() {
        use dilih_loader::heap_sites::{apply, sites};
        let size = image.info().size_of_image as usize;
        let sites = sites();
        // SAFETY: the image stays mapped, nothing of it has run yet, and the
        // cells and the call are statics of `dilih-gpu`.
        match unsafe { apply(image.base(), size, dilih_hle::heap_hooks::cells_address(), dilih_hle::heap_hooks::resolve_address(), &sites) } {
            Ok((hooked, mirror)) => {
                println!("heap hooks: {} places of the title's stores into its view heap hooked", hooked.len());
                dilih_hle::heap_hooks::hooked(image.base(), size, hooked.iter().map(|h| (h.span, h.stub, h.len)).collect(), mirror);
                // The trace of the writers no hook took, beside the crash log.
                dilih_hle::heap_hooks::trace_to(temp.with_file_name("heap-writers.tsv"));
            }
            Err(why) => {
                println!("heap hooks: off for this executable: {why}");
                dilih_hle::heap_hooks::refused(&why);
            }
        }
    }
    // The frame rate (DILIH_FRAME_INTERVAL_MS, off without it): our frame
    // clock ticks at that interval (dilih-gpu), and the title is given
    // the matching rate in place of its setting's 30 (DILIH_TITLE_FPS
    // overrides it; `off` leaves the title alone).
    #[cfg(windows)]
    if execute && let Some(ms) = dilih_loader::frame_rate::asked_interval_ms() {
        use dilih_loader::frame_rate::{Patched, SITES, apply, title_interval_us, title_rate};
        let asked = std::env::var("DILIH_TITLE_FPS").ok();
        match title_rate(ms, asked.as_deref()) {
            Some(rate) => {
                let size = image.info().size_of_image as usize;
                // SAFETY: the image stays mapped and nothing of it has run yet.
                let done = unsafe { apply(image.base(), size, rate, &SITES) };
                let patched = done.iter().filter(|d| **d == Patched::Done).count();
                println!(
                    "frame rate: our clock {ms} ms; the title's rate {rate} ({patched} of {} reads of its setting patched; it asks for {} us at 60 Hz)",
                    SITES.len(),
                    title_interval_us(rate, false)
                );
            }
            None => println!("frame rate: our clock {ms} ms; the title's own rate (30) left as it is"),
        }
    }
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    dilih_loader::report_crashes();
    dilih_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    dilih_hle::runtime::use_console_timers();
    #[cfg(feature = "diagnostics")]
    diagnostics(&image, &cfg);
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    dilih_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // The title-code hooks of `DILIH_READBACK_SET`,
    // `DILIH_READBACK_LOCKS`, `DILIH_STREAM_METER`, `DILIH_CHUNK_METER`,
    // `DILIH_CHUNK_COUNT` (all off unless asked for).
    // SAFETY: the mapped title image, none of whose code has run yet.
    #[cfg(windows)]
    unsafe { dilih_hle::readback::install(image.base()) };
    // (Coder H, F23) `DILIH_LOCK_METER`: after the read-back hooks (they own the unlock with DILIH_READBACK_LOCKS=1).
    // SAFETY: as above.
    #[cfg(windows)]
    unsafe { dilih_hle::lockhook::install(image.base()) };
    // `DILIH_PAGER_ARENA=count|1`: the streaming pager's entries counted, or replaced by our
    // arena (retail build only, every entry's bytes compared; nothing changes otherwise).
    // SAFETY: as above.
    #[cfg(windows)]
    unsafe { dilih_hle::pagerhooks::install(image.base(), hash.as_str() == native_1440p::RETAIL_BUILD) };
    // `DILIH_STREAM_FINALS=1`: streamed chunks final from placement to release (retail build only).
    // SAFETY: as above.
    #[cfg(windows)]
    unsafe { dilih_hle::streamfinals::install(image.base(), hash.as_str() == native_1440p::RETAIL_BUILD) };
    // `DILIH_STREAM_PIECES=count|1`: streamed buffers' copies sized to the buffer (retail build only).
    // SAFETY: as above.
    #[cfg(windows)]
    unsafe { dilih_hle::piecehooks::install(image.base(), hash.as_str() == native_1440p::RETAIL_BUILD) };
    // `DILIH_TITLE_SETTING` / `DILIH_TITLE_SETTINGS_DUMP=1`: the title's own graphics settings
    // read and changed live (nothing hooked unless one is set at the start).
    // SAFETY: as above.
    #[cfg(windows)]
    unsafe { dilih_hle::titlesettings::install(image.base()) };
    laps.lap("hooks and sites");
    println!("start          {}", laps.line());
    // `DILIH_KEEP_AWAKE` (on unless 0): the screen stays on and the PC awake
    // until the title's main thread is done (a pad through GameInput does not
    // reset Windows' idle timer); let go when this is dropped.
    let _awake = dilih_gpu::keepawake::hold();
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    println!("title exited with {code}");
    #[cfg(windows)]
    dilih_hle::heap_hooks::write_trace();
    Ok(())
}

/// The front end's steps before the title's first instruction, each timed:
/// the start line says where that time goes (the layer's own line, `load
/// phases`, goes on from the title's device call: `DILIH_LOAD_PHASES`).
#[cfg(any(windows, test))]
struct Laps {
    began: std::time::Instant,
    last: std::time::Instant,
    all: Vec<(&'static str, f64)>,
}

#[cfg(any(windows, test))]
impl Laps {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Self { began: now, last: now, all: Vec::new() }
    }

    /// The step `name` ends here.
    fn lap(&mut self, name: &'static str) {
        let now = std::time::Instant::now();
        self.all.push((name, (now - self.last).as_secs_f64() * 1e3));
        self.last = now;
    }

    fn line(&self) -> String {
        laps_line(&self.all, (self.last - self.began).as_secs_f64() * 1e3)
    }
}

/// The start line of `laps` (name, ms) that took `total` ms together.
#[cfg(any(windows, test))]
fn laps_line(laps: &[(&str, f64)], total: f64) -> String {
    let each: Vec<String> = laps.iter().map(|(name, ms)| format!("{name} {ms:.0} ms")).collect();
    format!("{}: {:.2} s before the title's first instruction", each.join(", "), total / 1e3)
}

/// The debugging aids (README): scheduled stack dumps, watched values and
/// memory saved on a crash.
#[cfg(all(windows, feature = "diagnostics"))]
fn diagnostics(image: &dilih_loader::LoadedImage, cfg: &dilih_core::Config) {
    dilih_loader::dump_stacks_on_schedule();
    dilih_loader::profile_on_schedule(dilih_hle::frame_phase);
    dilih_hle::modules::audio::capture::start();
    watch(image.base(), image.info().size_of_image as usize);
    poke(image.base(), image.info().size_of_image as usize);
    // Debugging aid: `DILIH_CRASH_SAVE=<rva>:<len>,...` (hex) writes those
    // title ranges to `crash-<rva>.bin` in the cache dir on a crash.
    let size = image.info().size_of_image as usize;
    let ranges = std::env::var("DILIH_CRASH_SAVE").unwrap_or_default();
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    dilih_loader::save_on_crash(
        ranges
            .split(',')
            .filter_map(|r| r.split_once(':'))
            .filter_map(|(rva, len)| Some((hex(rva)?, hex(len)?)))
            .filter(|&(rva, len)| rva.checked_add(len).is_some_and(|end| end <= size))
            .map(|(rva, len)| {
                let file = cfg.cache_dir.join(format!("crash-{rva:x}.bin"));
                (image.base() + rva, len, file)
            })
            .collect(),
    );
}

/// Debugging aid: `DILIH_WATCH=<rva>,...` (hex) logs the u32 at each
/// title+rva whenever it changes, polled every 5 ms (an engine's state, say).
#[cfg(all(windows, feature = "diagnostics"))]
fn watch(base: usize, size: usize) {
    let Ok(list) = std::env::var("DILIH_WATCH") else {
        return;
    };
    let rvas: Vec<usize> = list
        .split(',')
        .filter_map(|r| usize::from_str_radix(r.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&rva| rva + 4 <= size)
        .collect();
    std::thread::spawn(move || {
        let mut seen = vec![None; rvas.len()];
        loop {
            for (&rva, seen) in rvas.iter().zip(&mut seen) {
                // SAFETY: four bytes inside the mapped image, checked above.
                let value = unsafe { ((base + rva) as *const u32).read_volatile() };
                if *seen != Some(value) {
                    eprintln!("DILIH: title+{rva:#x} = {value:#x}");
                    *seen = Some(value);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
}

/// Debugging aid: `DILIH_POKE=<rva>:<byte>,...` (hex) writes the byte at
/// each title+rva twice a second. A title that ends itself when its main
/// loop has not ticked for a while (the title: 30 s) runs on
/// through slower frames with its tick flag poked. The address must be
/// writable title data.
#[cfg(all(windows, feature = "diagnostics"))]
fn poke(base: usize, size: usize) {
    let Ok(list) = std::env::var("DILIH_POKE") else {
        return;
    };
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let pokes: Vec<(usize, u8)> = list
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(rva, byte)| Some((hex(rva)?, u8::try_from(hex(byte)?).ok()?)))
        .filter(|&(rva, _)| rva < size)
        .collect();
    std::thread::spawn(move || {
        loop {
            for &(rva, byte) in &pokes {
                // SAFETY: a byte inside the mapped image, checked above.
                unsafe { ((base + rva) as *mut u8).write_volatile(byte) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// DLLs the host or our runtime provide are never taken from the title.
#[cfg(windows)]
fn title_dll(host: &dilih_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !dilih_hle::registry().iter().any(|m| m.serves(dll))
}

/// Binds the title's imports of its acceleration-structure builder's batched build and
/// prebuild query to ours (`dilih_hle::dxr_decode::hook`) where that path is on;
/// everything else as resolved.
#[cfg(windows)]
struct BuilderWatch<'a>(&'a dyn dilih_loader::ImportResolver);

#[cfg(windows)]
impl dilih_loader::ImportResolver for BuilderWatch<'_> {
    fn resolve(&self, dll: &str, symbol: &dilih_pe::ImportSymbol) -> dilih_loader::Resolution {
        use dilih_loader::{Provenance, Resolution};
        let found = self.0.resolve(dll, symbol);
        if let Resolution::Found { address, provenance: Provenance::Title } = found
            && dll.eq_ignore_ascii_case("XboxBvhBuilder.dll")
            && let dilih_pe::ImportSymbol::Name { name, .. } = symbol
            && let Some(wrapper) = dilih_hle::dxr_decode::hook(name, address)
        {
            return Resolution::Found { address: wrapper, provenance: Provenance::Title };
        }
        found
    }
}

/// The DLLs among `imported` (the main image's static imports) that must
/// come from the title's folder (`wanted`) but were not mapped from it:
/// none of their imports can be bound. Each named once, case ignored.
#[cfg(any(windows, test))]
fn absent_title_dlls(
    imported: &[&str],
    mapped: &[&str],
    wanted: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let known = |list: &[&str]| list.iter().any(|m| m.eq_ignore_ascii_case(dll));
        if wanted(dll) && !known(mapped) && !absent.iter().any(|a| a.eq_ignore_ascii_case(dll)) {
            absent.push(dll.to_owned());
        }
    }
    absent
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
#[cfg(windows)]
struct LateDlls {
    host: dilih_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: dilih_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, dilih_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, dilih_loader::BindReport),
    ) -> Result<Option<usize>> {
        use dilih_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = dilih_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = dilih_hle::HleResolver::new(self.host.clone());
                let old = dilih_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = dilih_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

#[cfg(windows)]
impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

#[cfg(test)]
mod laps_tests {
    use super::{Laps, laps_line};

    #[test]
    fn the_start_line_names_each_step_and_the_whole() {
        let line = laps_line(&[("executable read", 112.4), ("prepared and patched", 240.6), ("mapped", 80.0)], 433.0);
        assert_eq!(
            line,
            "executable read 112 ms, prepared and patched 241 ms, mapped 80 ms: 0.43 s before the title's first instruction"
        );
    }

    /// The laps are the times between calls, and add up to the whole.
    #[test]
    fn laps_add_up() {
        let mut laps = Laps::new();
        std::thread::sleep(std::time::Duration::from_millis(5));
        laps.lap("first");
        laps.lap("second");
        assert_eq!(laps.all.len(), 2);
        assert!(laps.all[0].1 >= 4.0, "{:?}", laps.all);
        let whole = (laps.last - laps.began).as_secs_f64() * 1e3;
        assert!((laps.all.iter().map(|l| l.1).sum::<f64>() - whole).abs() < 0.01);
        assert!(laps.line().starts_with("first "));
    }
}

#[cfg(test)]
mod absent_tests {
    use super::absent_title_dlls;

    #[test]
    fn title_dlls_missing_from_the_folder_are_named_once() {
        // The host provides kernel32, our runtime d3d12_xs; the rest are the
        // title's own (#930: the four DLLs beside the executable missing).
        let wanted = |dll: &str| {
            !["KERNEL32.dll", "d3d12_xs.dll"]
                .iter()
                .any(|h| h.eq_ignore_ascii_case(dll))
        };
        let imported = [
            "KERNEL32.dll",
            "d3d12_xs.dll",
            "XboxBvhBuilder.dll",
            "MSVCP140.dll",
            "Bink2Scarlett.dll",
            "xboxbvhbuilder.dll",
        ];
        let mapped = ["msvcp140.dll"];
        assert_eq!(
            absent_title_dlls(&imported, &mapped, &wanted),
            ["XboxBvhBuilder.dll", "Bink2Scarlett.dll"]
        );
    }

    #[test]
    fn a_complete_package_has_nothing_absent() {
        let wanted = |dll: &str| dll.starts_with("Title");
        assert!(absent_title_dlls(&["Title.dll", "Host.dll"], &["TITLE.DLL"], &wanted).is_empty());
        assert!(absent_title_dlls(&[], &[], &wanted).is_empty());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::{Arc, Mutex};

    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(super::LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (theirs, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                theirs.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn cpu_feature_check_matches_host() {
        let skip = std::env::var(super::SKIP_CPU_CHECK_ENV).ok();
        #[cfg(target_arch = "x86_64")]
        let expected_ok =
            std::arch::is_x86_feature_detected!("avx2") || skip.as_deref() == Some("1");
        #[cfg(not(target_arch = "x86_64"))]
        let expected_ok = true;
        assert_eq!(super::check_cpu_features().is_ok(), expected_ok);
    }
}

#[cfg(test)]
mod cpu_check_tests {
    use super::{SKIP_CPU_CHECK_ENV, check_cpu_features_with};

    #[test]
    fn avx2_present_passes() {
        assert!(check_cpu_features_with(true, None).is_ok());
        assert!(check_cpu_features_with(true, Some("0")).is_ok());
        assert!(check_cpu_features_with(true, Some("1")).is_ok());
    }

    #[test]
    fn avx2_missing_fails_with_clear_error() {
        for skip in [None, Some(""), Some("0"), Some("true")] {
            let err = check_cpu_features_with(false, skip).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AVX2"), "unexpected error: {msg}");
            assert!(msg.contains("Xbox Series"), "unexpected error: {msg}");
            assert!(msg.contains(SKIP_CPU_CHECK_ENV), "unexpected error: {msg}");
        }
    }

    #[test]
    fn skip_env_var_bypasses_missing_avx2() {
        assert!(check_cpu_features_with(false, Some("1")).is_ok());
    }
}

#[cfg(all(test, not(feature = "mimalloc")))]
mod allocator_switch_tests {
    use super::allocator_asked_for;

    /// A build without mimalloc says so when the switch asks for another
    /// allocator; unset, empty, `0` and `system` ask for none.
    #[test]
    fn a_switch_this_build_cannot_serve_is_said() {
        for asks in ["mimalloc", "mi", "1", " MiMalloc ", "anything else"] {
            assert!(allocator_asked_for(Some(asks)), "{asks:?}");
        }
        for none in [None, Some(""), Some(" "), Some("0"), Some("system"), Some(" System ")] {
            assert!(!allocator_asked_for(none), "{none:?}");
        }
    }
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: Unimplemented, _: bool, _: bool, _: Console) -> Result<()> {
    anyhow::bail!("running titles requires Windows")
}
