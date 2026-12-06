//! Timed settings changes for measuring runs, `LARP_SETTINGS_SCRIPT=<path>`
//! (dev): one `<seconds>s <key> <value>` a line (`#` starts a comment),
//! seconds since the settings file was read, or with `LARP_SETTINGS_SCRIPT_AFTER=<file>`
//! since that file appeared (a runner writes it when the world is in). Each change is given as the
//! F10 menu gives it, without writing the settings file, and logged with
//! its time (`settings script:`), so a run can measure options against each
//! other on the same pans. A bad line refuses the whole script.

use std::time::{Duration, Instant};

use super::menu::change;
use super::{parse, state};

/// The steps of `text`: when, the option's key, its value's text.
fn steps(text: &str) -> Result<Vec<(Duration, String, String)>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let [when, key, value @ ..] = words.as_slice() else {
            return Err(format!("line {}: not `<seconds>s <key> <value>`", n + 1));
        };
        let secs = when
            .strip_suffix('s')
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s >= 0.0)
            .ok_or_else(|| format!("line {}: `{when}` is not `<seconds>s`", n + 1))?;
        if value.is_empty() {
            return Err(format!("line {}: no value", n + 1));
        }
        out.push((Duration::from_secs_f64(secs), (*key).to_owned(), value.join(" ")));
    }
    out.sort_by_key(|s| s.0);
    Ok(out)
}

/// Starts the script `LARP_SETTINGS_SCRIPT` names, if any. Call after
/// [`super::load`].
pub(super) fn start() {
    let Some(path) = std::env::var_os("LARP_SETTINGS_SCRIPT").filter(|p| !p.is_empty()) else { return };
    let path = std::path::PathBuf::from(path);
    let steps = match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| steps(&t)) {
        Ok(steps) => steps,
        Err(e) => {
            tracing::warn!(path = %path.display(), "settings script: {e}; none is played");
            return;
        }
    };
    tracing::info!(path = %path.display(), steps = steps.len(), "settings script: played");
    let after = std::env::var_os("LARP_SETTINGS_SCRIPT_AFTER").filter(|p| !p.is_empty()).map(std::path::PathBuf::from);
    let _ = std::thread::Builder::new().name("larp-settings-script".into()).spawn(move || {
        if let Some(flag) = after {
            while !flag.exists() {
                std::thread::sleep(Duration::from_secs(1));
            }
            tracing::info!(flag = %flag.display(), "settings script: its clock starts");
        }
        let started = Instant::now();
        for (when, key, value) in steps {
            std::thread::sleep(when.saturating_sub(started.elapsed()));
            let mut guard = state();
            let Some(s) = guard.as_mut() else { return };
            let Some(o) = s.opts.iter().position(|o| o.def.key == key) else {
                tracing::warn!("settings script: unknown key {key}");
                continue;
            };
            let Some(pick) = parse(s.opts[o].def, &value) else {
                tracing::warn!("settings script: `{value}` is not a value of {key}");
                continue;
            };
            change(s, o, pick, false);
            drop(guard);
            tracing::info!("settings script: {key} = {value} at {:.1} s", started.elapsed().as_secs_f64());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_parse_sort_and_refuse() {
        let s = steps("# c\n300s shadow_soft_shadows high\n200.5s lod_scale 0.5 # x\n").unwrap();
        assert_eq!(s[0], (Duration::from_secs_f64(200.5), "lod_scale".into(), "0.5".into()));
        assert_eq!(s[1].1, "shadow_soft_shadows");
        assert!(steps("300 lod_scale 1").is_err());
        assert!(steps("300s lod_scale").is_err());
    }
}
