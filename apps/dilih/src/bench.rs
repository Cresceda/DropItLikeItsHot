//! `dilih replay-bench`: a submit recording (`DILIH_SUBMIT_RECORD`) run
//! again without the title (README "Submit bench").

use std::path::PathBuf;

use anyhow::{Result, anyhow};
use clap::Args;

#[derive(Args)]
pub(crate) struct ReplayBench {
    /// The recording (a `rec-*` folder), or the folder above it (its newest).
    recording: PathBuf,
    /// Frames counted after the warm-up (default: all that follow).
    #[arg(long)]
    frames: Option<usize>,
    /// Frames played first and not counted.
    #[arg(long, default_value_t = 30)]
    warm: usize,
    /// A switch for this run, as NAME=VALUE (repeatable): as if it were set
    /// in the environment. An A/B is two runs.
    #[arg(long = "env", value_name = "NAME=VALUE")]
    env: Vec<String>,
    /// One line per counted frame, as CSV, to this file.
    #[arg(long)]
    csv: Option<PathBuf>,
    /// Play even if the PC's free memory looks too small for it.
    #[arg(long)]
    force: bool,
}

pub(crate) fn run(b: ReplayBench) -> Result<()> {
    for pair in &b.env {
        let (name, value) = pair.split_once('=').ok_or_else(|| anyhow!("--env {pair}: NAME=VALUE"))?;
        // SAFETY: before anything of the host reads its switches; the log's
        // thread reads no environment.
        unsafe { std::env::set_var(name, value) };
    }
    let mut switches: Vec<String> = std::env::vars().filter(|(k, _)| k.starts_with("DILIH_")).map(|(k, v)| format!("{k}={v}")).collect();
    switches.sort();
    let options = dilih_gpu::subrec::Options { frames: b.frames, warm: b.warm, csv: b.csv, force: b.force };
    let report = dilih_gpu::subrec::play(&b.recording, &options)?;
    println!("switches: {}", if switches.is_empty() { "none".to_owned() } else { switches.join(" ") });
    print!("{report}");
    Ok(())
}
