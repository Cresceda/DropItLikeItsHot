//! The TOOLS page: the logs and cache folders opened in Explorer, and the
//! report bundle (the newest log, `launcher.ini` and a summary of this PC
//! and run, zipped onto the Desktop) for testers' bug reports. Each runs on
//! a thread of its own and says on the status line when it is done.

use std::io;
use std::path::{Path, PathBuf};

use super::model::{SETTINGS, Tool};
use super::zip::{Zip, dos_time};

/// The most of a log the bundle takes: its end.
const LOG_TAIL: u64 = 256 << 20;

/// Starts `tool`; what the status line says meanwhile.
pub(super) fn run(tool: Tool) -> String {
    let started = std::thread::Builder::new().name("dilih-menu-tool".to_owned()).spawn(move || {
        let said = match tool {
            Tool::OpenLogs => open(&logs_dir()).map(|p| format!("OPENED {}", p.display())),
            Tool::OpenCache => open(&cache_dir()).map(|p| format!("OPENED {}", p.display())),
            Tool::Report => report().map(|p| format!("WRITTEN: {}", p.display())),
        };
        let text = match said {
            Ok(text) => text,
            Err(e) => {
                tracing::warn!(?tool, error = %e, "settings menu: a tool failed");
                format!("FAILED: {e}")
            }
        };
        tracing::info!(?tool, "settings menu: {text}");
        super::set_status(text.to_ascii_uppercase());
    });
    match (started, tool) {
        (Err(e), _) => format!("FAILED: {e}"),
        (Ok(_), Tool::Report) => "WRITING THE REPORT BUNDLE...".to_owned(),
        (Ok(_), _) => "OPENING...".to_owned(),
    }
}

fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from)
}

/// The newest `.log` file in `dir`, with its time.
fn newest_log(dir: &Path) -> Option<(std::time::SystemTime, PathBuf)> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("log")))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max()
}

/// Where run logs go: the launcher's folder, or `runs` of the repository
/// the start script ran from (beside the binary or two folders up); the one
/// with the newest log.
fn log_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![local_app_data().join("dilih").join("logs")];
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        dirs.extend([exe_dir.join("runs"), exe_dir.join("..").join("runs"), exe_dir.join("..").join("..").join("runs")]);
    }
    dirs
}

fn logs_dir() -> PathBuf {
    let dirs = log_dirs();
    dirs.iter()
        .filter_map(|d| newest_log(d).map(|(at, _)| (at, d.clone())))
        .max()
        .map_or_else(|| dirs[0].clone(), |(_, d)| d)
}

/// The cache folder: `DILIH_CACHE_DIR`, else the layer's default.
fn cache_dir() -> PathBuf {
    std::env::var_os("DILIH_CACHE_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| local_app_data().join("dilih").join("cache"), PathBuf::from)
}

/// Opens `dir` in Explorer (made first if it is not there yet).
fn open(dir: &Path) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let shown = PathBuf::from(dir.to_string_lossy().trim_start_matches(r"\\?\"));
    std::process::Command::new("explorer.exe").arg(&shown).spawn()?;
    Ok(shown)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The Desktop folder as Explorer names it (moved into OneDrive, say),
/// else the profile's `Desktop`.
fn desktop() -> PathBuf {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders");
    let name = wide("Desktop");
    let mut buffer = [0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: NUL-terminated names that outlive the call, and a buffer of `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(0);
    if status == 0 && len > 0 {
        let path = PathBuf::from(String::from_utf16_lossy(&buffer[..len]));
        if path.is_dir() {
            return path;
        }
    }
    std::env::var_os("USERPROFILE").map_or_else(|| local_app_data().join("dilih"), |p| PathBuf::from(p).join("Desktop"))
}

/// The end of the file at `path`, at most `most` bytes (shared with the
/// writer that has it open).
fn tail(path: &Path, most: u64) -> io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(most)))?;
    let mut out = Vec::with_capacity(len.min(most) as usize);
    file.take(most).read_to_end(&mut out)?;
    Ok(out)
}

/// The summary: the STATUS page, the settings saved and running, and every
/// `DILIH_` switch of this run.
fn summary() -> String {
    let menu = super::state().as_ref().and_then(|s| s.menu.clone());
    let mut out = String::from("DILIH report bundle\r\n\r\n");
    if let (Some(host), Some(menu)) = (crate::host::host(), menu.as_ref()) {
        for (name, value) in super::info(host) {
            out += &if value.is_empty() { format!("\r\n{name}\r\n") } else { format!("{name}: {value}\r\n") };
        }
        out += "\r\nSettings (saved for the next start / this run):\r\n";
        for (i, s) in SETTINGS.iter().enumerate() {
            let now = menu.running(i).map_or("?", |c| s.choices[c].label);
            out += &format!("{}: {} / {now}\r\n", s.label, s.choices[menu.saved(i)].label);
        }
    }
    out += "\r\nSwitches:\r\n";
    let mut vars: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
        .filter(|(k, _)| k.starts_with("DILIH_"))
        .collect();
    vars.sort();
    for (k, v) in vars {
        out += &format!("{k}={v}\r\n");
    }
    out
}

/// Writes the report bundle; its path.
fn report() -> io::Result<PathBuf> {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut t = SYSTEMTIME::default();
    // SAFETY: room for the answer.
    unsafe { GetLocalTime(&mut t) };
    let name = format!(
        "dilih-report-{:04}{:02}{:02}-{:02}{:02}{:02}.zip",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    let path = desktop().join(name);
    let when = dos_time(t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let mut zip = Zip::new(io::BufWriter::new(std::fs::File::create(&path)?), when);
    zip.add("summary.txt", summary().as_bytes())?;
    if let Some(ini) = super::ini::path().filter(|p| p.is_file()) {
        zip.add("launcher.ini", &std::fs::read(ini)?)?;
    }
    let newest = log_dirs().iter().filter_map(|d| newest_log(d)).max();
    if let Some((_, log)) = newest {
        let name = log.file_name().map_or_else(|| "run.log".into(), |n| n.to_string_lossy().into_owned());
        zip.add(&format!("logs/{name}"), &tail(&log, LOG_TAIL)?)?;
    }
    zip.finish()?;
    Ok(path)
}
