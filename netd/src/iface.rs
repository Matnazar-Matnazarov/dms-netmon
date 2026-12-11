//! Picks the interface to account and names the network it is on.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

fn sys(dev: &str, file: &str) -> String {
    fs::read_to_string(format!("/sys/class/net/{dev}/{file}"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Backed by real hardware: excludes lo, docker bridges, veth, tun (VPN/WARP), and so on.
/// Traffic through a VPN also crosses the physical link, so counting the physical one is exact.
pub fn is_physical(dev: &str) -> bool {
    Path::new(&format!("/sys/class/net/{dev}/device")).exists()
}

pub fn is_wireless(dev: &str) -> bool {
    Path::new(&format!("/sys/class/net/{dev}/wireless")).exists() || sys(dev, "uevent").contains("DEVTYPE=wlan")
}

pub fn exists(dev: &str) -> bool {
    Path::new(&format!("/sys/class/net/{dev}")).exists()
}

/// Same order as the QML plugin: pinned interface, then the first physical interface
/// with a default route, then a physical one that is up with carrier, then any up one.
pub fn pick(preferred: Option<&str>, default_routes: &[String], candidates: &[String]) -> Option<String> {
    if let Some(p) = preferred {
        return exists(p).then(|| p.to_string());
    }
    if let Some(dev) = default_routes.iter().find(|d| is_physical(d)) {
        return Some(dev.clone());
    }
    let mut names: Vec<&String> = candidates.iter().filter(|d| is_physical(d)).collect();
    names.sort();
    let mut fallback = None;
    for dev in names {
        let state = sys(dev, "operstate");
        if state == "up" && sys(dev, "carrier") == "1" {
            return Some(dev.clone());
        }
        if fallback.is_none() && (state == "up" || state == "unknown") {
            fallback = Some(dev.clone());
        }
    }
    fallback
}

/// Interface is administratively or physically down.
pub fn is_down(dev: &str) -> bool {
    sys(dev, "operstate") == "down"
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Extracts the SSID from `iw dev <if> link` output.
pub fn ssid_from_iw(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("SSID: ").map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
}

/// Extracts the SSID from `nmcli -t -f device,active,ssid dev wifi` output for `dev`.
pub fn ssid_from_nmcli(text: &str, dev: &str) -> Option<String> {
    let prefix = format!("{dev}:yes:");
    text.lines()
        .find_map(|l| l.strip_prefix(&prefix).map(|s| s.replace("\\:", ":")))
        .filter(|s| !s.is_empty())
}

/// Looks up the SSID with the tools that are installed. Called rarely: on interface change
/// and on a slow refresh, never on every sample.
pub fn lookup_ssid(dev: &str) -> Option<String> {
    if let Some(s) = run("iw", &["dev", dev, "link"]).as_deref().and_then(ssid_from_iw) {
        return Some(s);
    }
    if let Some(s) = run("iwgetid", &["-r", dev]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        return Some(s);
    }
    run("nmcli", &["-t", "-c", "no", "-f", "device,active,ssid", "dev", "wifi"])
        .as_deref()
        .and_then(|t| ssid_from_nmcli(t, dev))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iw_link() {
        let t = "Connected to aa:bb:cc:dd:ee:ff (on wlan0)\n\tSSID: Zyxel_2F08\n\tfreq: 5180\n";
        assert_eq!(ssid_from_iw(t).as_deref(), Some("Zyxel_2F08"));
        assert_eq!(ssid_from_iw("Not connected.\n"), None);
    }

    #[test]
    fn parses_nmcli_with_escaped_colon() {
        let t = "wlan0:no:Other\nwlan0:yes:My\\:Net\np2p-dev-wlan0:no:\n";
        assert_eq!(ssid_from_nmcli(t, "wlan0").as_deref(), Some("My:Net"));
        assert_eq!(ssid_from_nmcli(t, "wlan1"), None);
    }
}
