//! `dilih`: the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository); `nv-profile` alone
//! writes a driver profile, and only when asked (from an administrator prompt).

#[cfg(windows)]
mod bench;
mod census;
mod checks;
mod gate;
mod inspect;
#[cfg(windows)]
mod nvprofile;
// The counters of an instrumented build, written while the title runs (`scripts\build-fast.ps1 -Pgo`).
#[cfg(any(dilih_pgo, test))]
mod pgo;
#[cfg(all(windows, feature = "diagnostics"))]
mod replay;
mod run;
mod scanmemo;
mod shaderdone;
mod shader;
mod translate;
#[cfg(windows)]
mod warm;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "dilih",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the configured
    /// game and test-title directories.
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found.
        #[arg(long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
        /// Only the shaders with these hashes (the 16 hex digits a run's log names a shader
        /// by), comma-separated.
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`DILIH_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
        /// Warm the run's shader cache: a file of shader hashes (the 16
        /// hex digits a run's log names a shader by, anywhere in a line);
        /// the containers with those hashes are translated into the
        /// cache and nothing else is done. Set `DILIH_HOST_WAVE` and
        /// `DILIH_VIEW_LIMIT` to what the run's log says of the host.
        #[arg(long)]
        warm: Option<PathBuf>,
    },
    /// Translate every shader found (as `translate` finds them) into the
    /// shader cache, so that no run has to: a few minutes, once per change
    /// of the translator.
    Shaders {
        paths: Vec<PathBuf>,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
    },
    /// Make the host pipelines of every pipeline the title ever created
    /// (runs with `DILIH_PIPELINE_BOOK=1` write them down), so that the
    /// driver's cache on disk has them before a run needs one: once per change
    /// of the translator or the driver. Goes on where it was stopped. With
    /// `--library` they are also written into the host pipeline library a
    /// run loads from.
    #[cfg(windows)]
    Warm {
        /// Processes at once (default: the logical cores less two).
        #[arg(long)]
        jobs: Option<usize>,
        /// At most this many pipelines.
        #[arg(long)]
        limit: Option<usize>,
        /// Those made before too.
        #[arg(long)]
        again: bool,
        /// Only the pipelines earlier runs drew with.
        #[arg(long)]
        used: bool,
        /// Also write the pipelines made into the host pipeline library of
        /// this translation, where the next run loads them instead of
        /// making them: each process saves what it made as a piece, and the
        /// pieces are put into one at the end. Meant with `--used` (the
        /// library keeps 2 GB). Off without it: the driver's cache alone.
        #[arg(long)]
        library: bool,
        /// (What the processes it starts are given: numbers, or `@` and a
        /// file of them.)
        #[arg(long, hide = true)]
        these: Option<String>,
        /// (The warm-up a started process writes the library for.)
        #[arg(long, hide = true)]
        library_tag: Option<String>,
        /// (The started process that puts the pieces into one.)
        #[arg(long, hide = true)]
        merge: bool,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run {
        exe: PathBuf,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Actually start the title. Without it, stop after binding.
        #[arg(long)]
        execute: bool,
        /// The console model the title sees (device type, memory).
        #[arg(long, value_enum, default_value_t = Console::SeriesX)]
        console: Console,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Run a captured frame's GPU work again (diagnostics builds; see
    /// docs/replay.md).
    #[cfg(all(windows, feature = "diagnostics"))]
    Replay(replay::Replay),
    /// Run a submit recording (DILIH_SUBMIT_RECORD) again without the title
    /// and time the submitting thread's work (README "Submit bench").
    #[cfg(windows)]
    ReplayBench(bench::ReplayBench),
    /// Show the resolved configuration and check it.
    Config,
    /// Raise NVIDIA's shader heap for the title (512 MiB by default) to 2 GiB, or --mb 1024, in a
    /// driver profile of its own: with ray tracing the device was lost (0x887A0005) once the heap
    /// filled. Needs an administrator prompt; --status shows the setting, --remove deletes the
    /// profile. Never run on its own: the launcher's "Shader heap" button asks first.
    #[cfg(windows)]
    NvProfile {
        /// The shader heap's size, MiB: 1024 or 2048.
        #[arg(long, default_value_t = 2048)]
        mb: u32,
        /// Delete the profile this made instead.
        #[arg(long, conflicts_with = "status")]
        remove: bool,
        /// Only show what the driver applies now (no administrator needed).
        #[arg(long)]
        status: bool,
        /// Another exe name the title runs as; may be given again.
        #[arg(long = "exe", value_name = "NAME")]
        exes: Vec<String>,
    },
    /// What the launcher says before a start, a line each: `build <commit> <commit time>`, then
    /// `notice <text>` for desktop memory under its sticks' speed and for missing or damaged
    /// archives of the game in GAME (its folder or executable; only names, sizes and the first
    /// four bytes of each archive are read).
    Checks { game: Option<PathBuf> },
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
}

fn main() -> Result<()> {
    dilih_core::logging::init("info");
    // The audio recorder `run` starts for `DILIH_AUDIO_CAPTURE`.
    #[cfg(all(windows, feature = "diagnostics"))]
    if dilih_hle::modules::audio::capture::child() {
        return Ok(());
    }
    let cli = Cli::parse();
    match cli.command {
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
            only,
        } => shader::run(paths, verbose || disasm, disasm, &only),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
            warm,
        } => {
            // `DILIH_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            if let Some(n) = std::env::var("DILIH_VIEW_LIMIT").ok().and_then(|v| v.parse().ok()) {
                dilih_shader::emit::set_view_heap_limit(n);
            }
            // `DILIH_HOST_WAVE=32`: translate as for a GPU whose waves are at most 32 lanes
            if let Some(n) = std::env::var("DILIH_HOST_WAVE").ok().and_then(|v| v.parse().ok()) {
                dilih_shader::emit::set_host_max_wave(n);
            }
            if let Some(file) = warm {
                return translate::warm(paths, &file, jobs);
            }
            translate::run(paths, validate, pipelines, list, jobs)
        }
        Command::Shaders { paths, jobs } => translate::precompile(paths, jobs),
        #[cfg(windows)]
        Command::Warm { jobs, limit, again, used, library, these, library_tag, merge } => {
            let started = these.map(|these| warm::Started { these, tag: library_tag, merge });
            warm::run(jobs, limit, again, used, library, started)
        }
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            title_args,
        } => {
            dilih_hle::runtime::set_title_args(title_args);
            // (An instrumented build only: its counters are written while the title runs.)
            #[cfg(dilih_pgo)]
            {
                if execute {
                    pgo::start();
                }
            }
            run::run(&exe, unimplemented, strict, execute, console)
        }
        #[cfg(all(windows, feature = "diagnostics"))]
        Command::Replay(options) => replay::run(options),
        #[cfg(windows)]
        Command::ReplayBench(options) => bench::run(options),
        Command::Config => show_config(),
        #[cfg(windows)]
        Command::NvProfile { mb, remove, status, exes } => {
            let own = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            let exes = nvprofile::exe_names(own.as_deref(), &exes);
            if remove {
                nvprofile::remove()
            } else if status {
                nvprofile::status(&exes)
            } else {
                nvprofile::install(mb, &exes)
            }
        }
        Command::Checks { game } => checks::run(game),
    }
}

fn show_config() -> Result<()> {
    let cfg = dilih_core::Config::load()?;
    let status = |p: &Option<PathBuf>| match p {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    println!(
        "config file : {}",
        cfg.source
            .as_ref()
            .map_or("(none)".into(), |p| p.display().to_string())
    );
    println!("game_dir    : {}", status(&cfg.game_dir));
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for t in &cfg.test_titles {
        println!("test_title  : {}", status(&Some(t.clone())));
    }
    for p in cfg
        .game_dir
        .iter()
        .chain(&cfg.test_titles)
        .chain([&cfg.cache_dir, &cfg.data_dir])
    {
        if let Err(e) = dilih_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

/// Paths given on the command line, or the configured game + test titles.
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let cfg = dilih_core::Config::load()?;
    let all: Vec<PathBuf> = cfg.game_dir.into_iter().chain(cfg.test_titles).collect();
    anyhow::ensure!(
        !all.is_empty(),
        "no paths given and none configured (see dilih.example.toml)"
    );
    Ok(all)
}
