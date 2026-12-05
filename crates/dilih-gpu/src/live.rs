//! Live switches: settings a harness changes while the title runs, so that
//! one run compares several of them in the same scene, without a load
//! between (`DILIH_LIVE_FILE`, README "Live switches").
//!
//! **The file.** `DILIH_LIVE_FILE=<path>` (a bare or relative path lies in
//! the folder of `DILIH_PRESS_FILE`, the run's folder under the harness):
//! lines appended to it are read about every half second, on a thread of
//! their own, whole lines only. A line holds one or more of:
//! - `NAME=value`: the live switch `NAME` (`DILIH_` may be left out, and
//!   `VICTORY_` stands for it) takes `value`, read as its variable would be;
//!   `NAME=` is as if the variable were unset.
//! - `LABEL=text`: the name of the segment that starts now (one word).
//! - `MARK` (or `MARK=text`, a new label): a new segment, switches as they are.
//!
//! `#` starts a comment. What one reading finds is applied together.
//!
//! **When a switch changes.** At a frame's end (our present of it,
//! [`frame`]): every line read since the last frame is applied there, at
//! once. Code that reads a switch in the middle of other work (the
//! submitting thread, storage workers) sees the new value from its next read
//! on; each switch made live says why a half-old, half-new frame is no harm
//! (its reader). A switch whose variable is set at the start begins with
//! that value, as before.
//!
//! **Segments.** Every change (or `MARK`) ends a segment: one line (log
//! target `dilih_gpu::host`, [`segment`]) with its label, the switches named
//! in the file so far and their values, its frames (mean, median, p90, p99,
//! the worst, those over 100 and 200 ms), and per frame: the submitting
//! thread's work and stands, preparing, copies, processor time of all
//! threads, draws. The first `DILIH_LIVE_SETTLE` seconds after a change (2
//! unless set) are left out, while caches and queues settle.
//!
//! Without `DILIH_LIVE_FILE` nothing of this runs: a switch is read once,
//! from its variable, and then costs an atomic load each read.

mod segment;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A setting that can change while the title runs: a `static`, read with
/// [`Switch::get`] wherever it is used (not kept).
pub struct Switch {
    name: &'static str,
    /// Its value from its text (`None`: the variable is unset).
    read: fn(Option<&str>) -> u64,
    value: AtomicU64,
    ready: AtomicBool,
}

impl Switch {
    /// The switch `name` (the variable it starts from, `DILIH_...`), whose
    /// value `read` makes of a text.
    pub const fn new(name: &'static str, read: fn(Option<&str>) -> u64) -> Self {
        Switch {
            name,
            read,
            value: AtomicU64::new(0),
            ready: AtomicBool::new(false),
        }
    }

    /// Its value now.
    #[inline]
    pub fn get(&'static self) -> u64 {
        if !self.ready.load(Ordering::Acquire) {
            self.register();
        }
        self.value.load(Ordering::Relaxed)
    }

    /// Whether its value is not 0.
    #[inline]
    pub fn on(&'static self) -> bool {
        self.get() != 0
    }

    /// The first read: from the live file if it named the switch already,
    /// else from its variable.
    #[cold]
    fn register(&'static self) {
        let mut reg = registry();
        if self.ready.load(Ordering::Relaxed) {
            return;
        }
        let text = match reg.preset.get(self.name) {
            Some(text) => text.clone(),
            None => std::env::var(self.name).ok(),
        };
        self.value
            .store((self.read)(text.as_deref()), Ordering::Relaxed);
        reg.switches.push(self);
        self.ready.store(true, Ordering::Release);
    }
}

/// On when the text is `1` (spaces around left out).
pub fn one(text: Option<&str>) -> u64 {
    u64::from(text.is_some_and(|v| v.trim() == "1"))
}

/// On when set to anything but `0`.
pub fn set_not_zero(text: Option<&str>) -> u64 {
    u64::from(text.is_some_and(|v| v.trim() != "0"))
}

/// On unless set to `0`.
pub fn unless_zero(text: Option<&str>) -> u64 {
    u64::from(text.is_none_or(|v| v.trim() != "0"))
}

/// The number the text holds; 0 unset or not a number.
pub fn number(text: Option<&str>) -> u64 {
    text.and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}

/// A value that changes with the text, for a switch read as text ([`text`]); 0 unset.
pub fn text_hash(text: Option<&str>) -> u64 {
    use std::hash::{Hash, Hasher};
    text.map_or(0, |t| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        t.hash(&mut h);
        h.finish() | 1
    })
}

/// The text the switch `name` has now: the live file's if it named it, else its variable's.
pub fn text(name: &str) -> Option<String> {
    match registry().shown.get(name) {
        Some(t) if t == "-" => None,
        Some(t) => Some(t.clone()),
        None => std::env::var(name).ok(),
    }
}

/// The switches read so far, and what the file said of those not read yet.
struct Registry {
    switches: Vec<&'static Switch>,
    /// Texts the file gave switches not read yet (taken at their first read).
    preset: BTreeMap<String, Option<String>>,
    /// Every switch the file named, and its text now.
    shown: BTreeMap<String, String>,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    switches: Vec::new(),
    preset: BTreeMap::new(),
    shown: BTreeMap::new(),
});

fn registry() -> MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One thing the file asks.
#[derive(Clone, Debug, PartialEq)]
enum Command {
    /// A switch (its `DILIH_` name) and its text (`None`: as if unset).
    Set(String, Option<String>),
    Label(String),
    /// A new segment, and its label if given.
    Mark(Option<String>),
}

/// A name as the file gives it, as its variable is named.
fn canonical(name: &str) -> String {
    let name = name.to_ascii_uppercase();
    if name.starts_with("DILIH_") {
        name
    } else {
        format!("DILIH_{}", name.strip_prefix("VICTORY_").unwrap_or(&name))
    }
}

/// The commands of one line, and the words of it that are none.
fn parse_line(line: &str) -> (Vec<Command>, Vec<String>) {
    let line = line.split('#').next().unwrap_or("");
    let (mut commands, mut bad) = (Vec::new(), Vec::new());
    for word in line
        .split(|c: char| c == ';' || c == '\u{feff}' || c.is_whitespace())
        .filter(|w| !w.is_empty())
    {
        let (name, value) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (word, None),
        };
        let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        match (name.to_ascii_uppercase().as_str(), value) {
            ("MARK", value) => commands.push(Command::Mark(
                value.filter(|v| !v.is_empty()).map(str::to_string),
            )),
            ("LABEL", Some(value)) => commands.push(Command::Label(value.to_string())),
            (_, Some(value)) if valid => commands.push(Command::Set(
                canonical(name),
                (!value.is_empty()).then(|| value.to_string()),
            )),
            _ => bad.push(word.to_string()),
        }
    }
    (commands, bad)
}

/// The live file, read from where the last reading ended.
struct Reader {
    path: PathBuf,
    offset: u64,
}

impl Reader {
    /// The whole lines appended since the last reading.
    fn read(&mut self) -> String {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut f) = std::fs::File::open(&self.path) else {
            return String::new();
        };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.offset {
            self.offset = 0; // replaced or cut short
        }
        let mut buf = Vec::new();
        if len > self.offset
            && f.seek(SeekFrom::Start(self.offset)).is_ok()
            && f.take(len - self.offset).read_to_end(&mut buf).is_ok()
            && let Some(end) = buf.iter().rposition(|&c| c == b'\n')
        {
            self.offset += end as u64 + 1;
            return String::from_utf8_lossy(&buf[..=end]).into_owned();
        }
        String::new()
    }
}

/// The file's path: `value` as given, or, relative, in the folder of the
/// press file (`press`) if there is one.
fn resolve(value: &str, press: Option<&Path>) -> PathBuf {
    let path = PathBuf::from(value.trim());
    match press.and_then(Path::parent) {
        Some(folder) if path.is_relative() => folder.join(path),
        _ => path,
    }
}

/// Commands read and not applied yet, and whether there are any.
static STAGED: Mutex<Vec<Command>> = Mutex::new(Vec::new());
static PENDING: AtomicBool = AtomicBool::new(false);

/// How often the file is read.
const POLL: Duration = Duration::from_millis(500);

/// With `DILIH_LIVE_FILE`: the time left out after a change, and the reading
/// thread started.
fn active() -> Option<Duration> {
    static ACTIVE: OnceLock<Option<Duration>> = OnceLock::new();
    *ACTIVE.get_or_init(|| {
        let value = std::env::var("DILIH_LIVE_FILE").ok().filter(|v| !v.trim().is_empty())?;
        let press = std::env::var_os("DILIH_PRESS_FILE").map(PathBuf::from);
        let path = resolve(&value, press.as_deref());
        let settle = std::env::var("DILIH_LIVE_SETTLE")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|s| (0.0..=60.0).contains(s))
            .unwrap_or(2.0);
        tracing::info!(
            target: "dilih_gpu::host",
            "live switches: reading {} (DILIH_LIVE_FILE), changes at a frame's end, {settle} s after each left out",
            path.display()
        );
        let mut reader = Reader { path, offset: 0 };
        let spawned = std::thread::Builder::new().name("dilih-live".into()).spawn(move || {
            loop {
                std::thread::sleep(POLL);
                let text = reader.read();
                let mut commands = Vec::new();
                for line in text.lines() {
                    let (got, bad) = parse_line(line);
                    if !bad.is_empty() {
                        tracing::warn!(target: "dilih_gpu::host", "DILIH_LIVE_FILE: {bad:?} not NAME=value, LABEL=text or MARK");
                    }
                    commands.extend(got);
                }
                if !commands.is_empty() {
                    STAGED.lock().unwrap_or_else(PoisonError::into_inner).extend(commands);
                    PENDING.store(true, Ordering::Release);
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(target: "dilih_gpu::host", "live switches: no thread to read the file ({e})");
            return None;
        }
        Some(Duration::from_secs_f64(settle))
    })
}

/// The segment under way and what is noted for the second under way.
struct State {
    segment: segment::Segment,
    label: String,
    /// The submitting thread's figures of the second under way: (frames,
    /// work, stands), per frame.
    submit: Option<(f64, f64, f64)>,
    /// The process's processor time at the last second's end, ms.
    cpu_ms: Option<f64>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A frame was shown (our present of it): its time noted, and what the file
/// asked since the last frame applied, ending the segment.
pub(crate) fn frame() {
    let Some(settle) = active() else {
        return;
    };
    let now = Instant::now();
    let mut state = state();
    let state = state.get_or_insert_with(|| State {
        segment: segment::Segment::new(0, now, Duration::ZERO),
        label: "-".into(),
        submit: None,
        cpu_ms: None,
    });
    state.segment.frame(now);
    if !PENDING.swap(false, Ordering::AcqRel) {
        return;
    }
    let commands = std::mem::take(&mut *STAGED.lock().unwrap_or_else(PoisonError::into_inner));
    if commands.is_empty() {
        return;
    }
    flip(state, &commands, now, settle);
}

/// Ends the segment under way and starts the next with `commands` applied;
/// the switches whose value changed.
fn flip(state: &mut State, commands: &[Command], now: Instant, settle: Duration) -> Vec<String> {
    let mut reg = registry();
    // The values the segment ran with: those named before, and those named
    // now for the first time as their variables set them.
    let mut values = reg.shown.clone();
    for c in commands {
        if let Command::Set(name, _) = c {
            values
                .entry(name.clone())
                .or_insert_with(|| std::env::var(name).unwrap_or_else(|_| "-".into()));
        }
    }
    let values: Vec<String> = values.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let report = state.segment.close(now);
    tracing::info!(target: "dilih_gpu::host", "{}", segment::line(&report, &state.label, &values.join(" ")));
    let mut changed = Vec::new();
    let mut set_any = false;
    for c in commands {
        match c {
            Command::Set(name, text) => {
                set_any = true;
                changed.extend(apply(&mut reg, name, text.as_deref()));
            }
            Command::Label(label) => state.label = label.clone(),
            Command::Mark(Some(label)) => state.label = label.clone(),
            Command::Mark(None) => {}
        }
    }
    let next = report.number + 1;
    state.segment = segment::Segment::new(next, now, if set_any { settle } else { Duration::ZERO });
    changed
}

/// Gives the switch `name` the text `text`: now if it was read before, at
/// its first read otherwise. Its name if its value changed.
fn apply(reg: &mut Registry, name: &str, text: Option<&str>) -> Option<String> {
    reg.shown
        .insert(name.to_string(), text.unwrap_or("-").to_string());
    let Some(switch) = reg.switches.iter().find(|s| s.name == name) else {
        reg.preset
            .insert(name.to_string(), text.map(str::to_string));
        tracing::info!(target: "dilih_gpu::host", "live: {name}={} (not read yet: taken at its first read)", text.unwrap_or(""));
        return None;
    };
    let new = (switch.read)(text);
    let was = switch.value.swap(new, Ordering::Relaxed);
    tracing::info!(target: "dilih_gpu::host", "live: {name}={} ({was} -> {new})", text.unwrap_or(""));
    (was != new).then(|| name.to_string())
}

/// Tests and benches: switch `name` (as its variable is named) takes `text`,
/// as a line of the live file sets it.
#[cfg(test)]
pub(crate) fn set_for_test(name: &str, text: Option<&str>) {
    apply(&mut registry(), name, text);
}

/// The frame-rate line's second ended: it began at `began`, held `frames`
/// frames, and per frame `preparing` and `copies` ms and `draws` draws.
pub(crate) fn second(began: Instant, frames: f64, preparing: f64, copies: f64, draws: f64) {
    if active().is_none() {
        return;
    }
    let cpu = process_cpu_ms();
    let mut state = state();
    let Some(state) = state.as_mut() else {
        return;
    };
    let cpu_ms = match (cpu, state.cpu_ms) {
        (Some(now), Some(then)) => Some(now - then),
        _ => None,
    };
    state.cpu_ms = cpu;
    let submit = state.submit.take();
    state.segment.window(
        began,
        segment::Window {
            frames,
            preparing,
            copies,
            draws,
            cpu_ms,
            submit,
        },
    );
}

/// The submitting thread's figures of the second under way, per frame of
/// its `frames`: ms it worked, ms it stood.
pub(crate) fn submit_second(frames: f64, busy: f64, stood: f64) {
    if active().is_none() {
        return;
    }
    if let Some(state) = state().as_mut() {
        state.submit = Some((frames, busy, stood));
    }
}

/// The processor time of all the process's threads so far, ms.
fn process_cpu_ms() -> Option<f64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let mut t = [FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        }; 4];
        let [created, exited, kernel, user] = &mut t;
        // SAFETY: our own process's pseudo handle, four writable FILETIMEs.
        let ok =
            unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) } != 0;
        let ticks =
            |f: &FILETIME| (u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime)) as f64;
        ok.then(|| (ticks(&t[2]) + ticks(&t[3])) / 1e4)
    }
    #[cfg(not(windows))]
    None
}

#[cfg(test)]
mod tests;
