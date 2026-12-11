//! User hooks: executables in `~/.config/dms-netd/hooks/<event>` (or a directory
//! `<event>.d/` of them) run on events, with details in environment variables.
//!
//! Events: `limit-80`, `limit-100` (daily data limit), `new-day`.
//! See `netd/hooks-examples/` for a data-saver example.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
}

fn executables(event: &str) -> Vec<PathBuf> {
    let dir = config_home().join("dms-netd/hooks");
    let mut out = vec![];
    let single = dir.join(event);
    let many = dir.join(format!("{event}.d"));
    let is_exec = |p: &PathBuf| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if is_exec(&single) {
        out.push(single);
    }
    if let Ok(rd) = fs::read_dir(&many) {
        let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(is_exec).collect();
        v.sort();
        out.extend(v);
    }
    out
}

/// Runs the event's hooks in the background; each is reaped by its own thread.
pub fn fire(event: &str, env: &[(&str, String)]) {
    for exe in executables(event) {
        let mut cmd = Command::new(&exe);
        cmd.env("DMS_NETD_EVENT", event).stdin(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        match cmd.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => eprintln!("dms-netd: hook {}: {e}", exe.display()),
        }
    }
}

/// The plugin's "Daily Data Limit" (GB) from DMS plugin settings, in bytes; 0 = off.
pub fn read_daily_limit_bytes() -> u64 {
    let path = config_home().join("dms/plugin_settings.json");
    let Ok(text) = fs::read_to_string(path) else { return 0 };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return 0 };
    let gb = v["networkIndicator"]["dailyLimitGb"].as_f64().unwrap_or(0.0);
    if gb > 0.0 {
        (gb * 1024.0 * 1024.0 * 1024.0) as u64
    } else {
        0
    }
}
