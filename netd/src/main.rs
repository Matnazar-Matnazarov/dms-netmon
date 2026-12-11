//! dms-netd: counts network traffic per day and per network, and publishes live speeds
//! for the DMS Network Indicator plugin.
//!
//! Outputs:
//! - `$XDG_RUNTIME_DIR/dms-netd/state.json`: rewritten every interval (tmpfs, no disk wear).
//! - `$XDG_DATA_HOME/dms-netd/usage.json`: daily history, saved every minute and on exit.

mod iface;
mod hooks;
mod procfs;
mod sockdiag;
mod usage;

use chrono::{Days as ChronoDays, Local};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use usage::Days;

const SSID_REFRESH: Duration = Duration::from_secs(30);
const SAVE_EVERY: Duration = Duration::from_secs(60);
const SAVE_AFTER_BYTES: u64 = 64 * 1024 * 1024;
const APPS_EVERY: Duration = Duration::from_secs(5);
const LIMIT_REREAD: Duration = Duration::from_secs(60);

const USAGE: &str = "\
dms-netd: network usage daemon for the DMS Network Indicator plugin

USAGE:
    dms-netd [OPTIONS]

OPTIONS:
    --interval-ms <N>   Sample interval in milliseconds (default 1000, min 250)
    --iface <NAME>      Account only this interface (default: auto, or $DMS_NETD_IFACE)
    --keep-days <N>     Days of history to keep (default 30)
    --import <PATH>     Merge history from a plugin state file, then exit
    --print             Print one sample as JSON, then exit
    -h, --help          Show this help
    -V, --version       Show the version
";

struct Opts {
    interval: Duration,
    iface: Option<String>,
    keep_days: u64,
    import: Option<PathBuf>,
    print: bool,
}

fn parse_args() -> Result<Opts, String> {
    let mut o = Opts {
        interval: Duration::from_millis(1000),
        iface: std::env::var("DMS_NETD_IFACE").ok().filter(|s| !s.is_empty() && s != "auto"),
        keep_days: 30,
        import: None,
        print: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match a.as_str() {
            "--interval-ms" => {
                let ms: u64 = val(&a)?.parse().map_err(|_| "--interval-ms: not a number")?;
                o.interval = Duration::from_millis(ms.max(250));
            }
            "--iface" => {
                let v = val(&a)?;
                o.iface = (v != "auto").then_some(v);
            }
            "--keep-days" => o.keep_days = val(&a)?.parse().map_err(|_| "--keep-days: not a number")?,
            "--import" => o.import = Some(PathBuf::from(val(&a)?)),
            "--print" => o.print = true,
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("dms-netd {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}\n\n{USAGE}")),
        }
    }
    Ok(o)
}

/// Counters at the last sample, kept on disk so traffic made while the daemon was
/// stopped (same boot, same interface) is still counted after a restart.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Last {
    iface: String,
    network: String,
    rx: u64,
    tx: u64,
}

#[derive(Serialize, Deserialize, Default)]
struct Store {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    boot_id: String,
    #[serde(default)]
    last: Option<Last>,
    #[serde(default)]
    days: Days,
    /// Last daily-limit event fired: "yyyy-mm-dd:80" or "yyyy-mm-dd:100".
    #[serde(default)]
    limit_fired: String,
}

#[derive(Serialize)]
struct AppRate {
    name: String,
    rx_bps: f64,
    tx_bps: f64,
}

#[derive(Serialize)]
struct State<'a> {
    version: u32,
    ts_ms: u64,
    interval_ms: u64,
    online: bool,
    iface: &'a str,
    wireless: bool,
    network: &'a str,
    rx_bps: f64,
    tx_bps: f64,
    today: &'a str,
    days: &'a Days,
    /// Applications moving data right now (TCP), busiest first.
    apps_now: &'a [AppRate],
    /// Daily limit from the plugin settings, 0 when off.
    limit_bytes: u64,
    /// Today's traffic reached the limit.
    data_saver: bool,
}

fn data_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("dms-netd/usage.json")
}

fn state_path() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("dms-netd-{}", current_uid())));
    base.join("dms-netd/state.json")
}

fn current_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    // /proc/self is owned by the process's uid; avoids a libc dependency.
    fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0)
}

fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id").map(|s| s.trim().to_string()).unwrap_or_default()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Writes through a temporary file and a rename, so readers never see a half-written file.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

fn load_store(path: &Path) -> Store {
    let Ok(text) = fs::read_to_string(path) else {
        return Store::default();
    };
    match serde_json::from_str(&text) {
        Ok(s) => s,
        Err(e) => {
            // Keep the unreadable file for inspection instead of overwriting history.
            let aside = path.with_extension(format!("corrupt-{}", now_ms()));
            let _ = fs::rename(path, &aside);
            eprintln!("dms-netd: {} unreadable ({e}); moved to {}", path.display(), aside.display());
            Store::default()
        }
    }
}

fn save_store(path: &Path, store: &Store) {
    match serde_json::to_vec(store) {
        Ok(bytes) => {
            if let Err(e) = write_atomic(path, &bytes) {
                eprintln!("dms-netd: cannot save {}: {e}", path.display());
            }
        }
        Err(e) => eprintln!("dms-netd: cannot encode usage: {e}"),
    }
}

fn import(store_path: &Path, from: &Path) -> Result<(), String> {
    let text = fs::read_to_string(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", from.display()))?;
    // Accept a plugin state file ({"days": {...}}) or a bare days map.
    let days_val = v.get("days").cloned().unwrap_or(v);
    let days: Days = serde_json::from_value(days_val).map_err(|e| format!("{}: {e}", from.display()))?;
    let mut store = load_store(store_path);
    let changed = usage::merge(&mut store.days, days);
    save_store(store_path, &store);
    println!("dms-netd: imported {changed} day(s) into {}", store_path.display());
    Ok(())
}

struct Prev {
    iface: String,
    rx: u64,
    tx: u64,
    at: Instant,
}

struct Daemon {
    opts: Opts,
    store_path: PathBuf,
    state_path: PathBuf,
    store: Store,
    boot_id: String,
    prev: Option<Prev>,
    network: String,
    wireless: bool,
    ssid_at: Option<Instant>,
    rx_bps: f64,
    tx_bps: f64,
    unsaved: u64,
    saved_at: Instant,
    recovered_gap: bool,
    meter: sockdiag::AppMeter,
    apps_at: Option<Instant>,
    apps_now: Vec<AppRate>,
    apps_error_logged: bool,
    limit_bytes: u64,
    limit_read_at: Option<Instant>,
    last_day: String,
}

impl Daemon {
    fn new(opts: Opts) -> Self {
        let store_path = data_path();
        let store = load_store(&store_path);
        Daemon {
            opts,
            state_path: state_path(),
            store_path,
            store,
            boot_id: boot_id(),
            prev: None,
            network: String::new(),
            wireless: false,
            ssid_at: None,
            rx_bps: 0.0,
            tx_bps: 0.0,
            unsaved: 0,
            saved_at: Instant::now(),
            recovered_gap: false,
            meter: sockdiag::AppMeter::default(),
            apps_at: None,
            apps_now: Vec::new(),
            apps_error_logged: false,
            limit_bytes: 0,
            limit_read_at: None,
            last_day: String::new(),
        }
    }

    fn today() -> String {
        Local::now().format("%Y-%m-%d").to_string()
    }

    fn go_offline(&mut self) {
        self.prev = None;
        self.rx_bps = 0.0;
        self.tx_bps = 0.0;
        self.ssid_at = None;
        self.network.clear();
        self.apps_now.clear();
    }

    fn resolve_network(&mut self, dev: &str, iface_changed: bool) {
        self.wireless = iface::is_wireless(dev);
        if !self.wireless {
            self.network = dev.to_string();
            return;
        }
        let stale = self.ssid_at.is_none_or(|t| t.elapsed() >= SSID_REFRESH);
        if iface_changed || stale || self.network.is_empty() {
            self.network = iface::lookup_ssid(dev).unwrap_or_else(|| dev.to_string());
            self.ssid_at = Some(Instant::now());
        }
    }

    /// One sample: read counters, update speeds and the day's totals.
    fn sample(&mut self) {
        let devs = procfs::parse_net_dev(&fs::read_to_string("/proc/net/dev").unwrap_or_default());
        let routes = procfs::default_route_ifaces(&fs::read_to_string("/proc/net/route").unwrap_or_default());
        let names: Vec<String> = devs.keys().cloned().collect();

        let picked = iface::pick(self.opts.iface.as_deref(), &routes, &names)
            .filter(|d| devs.contains_key(d) && !iface::is_down(d));
        let Some(dev) = picked else {
            self.go_offline();
            return;
        };
        let cur = devs[&dev];
        let iface_changed = self.prev.as_ref().is_none_or(|p| p.iface != dev);
        self.resolve_network(&dev, iface_changed);
        let today = Self::today();

        // First sample after start: count what moved while we were not running.
        if !self.recovered_gap {
            self.recovered_gap = true;
            if let Some(last) = self.store.last.clone() {
                if self.store.boot_id == self.boot_id && last.iface == dev {
                    let (gr, gt) = (procfs::counter_delta(last.rx, cur.rx), procfs::counter_delta(last.tx, cur.tx));
                    usage::add(&mut self.store.days, &today, &last.network, gr, gt);
                    self.unsaved += gr + gt;
                }
            }
        }

        let now = Instant::now();
        match &self.prev {
            Some(p) if p.iface == dev => {
                let (dr, dt) = (procfs::counter_delta(p.rx, cur.rx), procfs::counter_delta(p.tx, cur.tx));
                let secs = now.duration_since(p.at).as_secs_f64().max(0.001);
                self.rx_bps = dr as f64 / secs;
                self.tx_bps = dt as f64 / secs;
                let network = self.network.clone();
                usage::add(&mut self.store.days, &today, &network, dr, dt);
                self.unsaved += dr + dt;
            }
            _ => {
                // New interface: no baseline yet, so no speed spike.
                self.rx_bps = 0.0;
                self.tx_bps = 0.0;
            }
        }
        self.prev = Some(Prev { iface: dev.clone(), rx: cur.rx, tx: cur.tx, at: now });
        self.store.last = Some(Last { iface: dev, network: self.network.clone(), rx: cur.rx, tx: cur.tx });
        self.sample_apps(&today);
        self.check_day_and_limit(&today);
    }

    /// Per-app TCP counters, every APPS_EVERY: reading /proc/*/fd is the costly part.
    fn sample_apps(&mut self, today: &str) {
        let now = Instant::now();
        if self.apps_at.is_some_and(|t| now.duration_since(t) < APPS_EVERY) {
            return;
        }
        let socks = match sockdiag::tcp_sockets() {
            Ok(s) => s,
            Err(e) => {
                if !self.apps_error_logged {
                    eprintln!("dms-netd: per-app accounting off: {e}");
                    self.apps_error_logged = true;
                }
                return;
            }
        };
        let secs = self.apps_at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        self.apps_at = Some(now);
        let deltas = self.meter.sample(&socks, sockdiag::socket_owners);
        let mut rates = Vec::with_capacity(deltas.len());
        for (app, sent, received) in deltas {
            usage::add_app(&mut self.store.days, today, &app, received, sent);
            if secs > 0.0 {
                rates.push(AppRate { name: app, rx_bps: received as f64 / secs, tx_bps: sent as f64 / secs });
            }
        }
        rates.sort_by(|a, b| (b.rx_bps + b.tx_bps).total_cmp(&(a.rx_bps + a.tx_bps)));
        rates.truncate(8);
        self.apps_now = rates;
    }

    /// New-day and daily-limit hooks. The limit is the plugin's "Daily Data Limit" setting.
    fn check_day_and_limit(&mut self, today: &str) {
        if self.last_day != today {
            if !self.last_day.is_empty() {
                hooks::fire("new-day", &[("DMS_NETD_DATE", today.to_string())]);
            }
            self.last_day = today.to_string();
        }
        if self.limit_read_at.is_none_or(|t| t.elapsed() >= LIMIT_REREAD) {
            self.limit_bytes = hooks::read_daily_limit_bytes();
            self.limit_read_at = Some(Instant::now());
        }
        if self.limit_bytes == 0 {
            return;
        }
        let used = self.store.days.get(today).map(|d| d.rx + d.tx).unwrap_or(0);
        let level = if used >= self.limit_bytes { 100 } else if used * 10 >= self.limit_bytes * 8 { 80 } else { 0 };
        if level == 0 {
            return;
        }
        let tag = format!("{today}:{level}");
        if self.store.limit_fired == tag || self.store.limit_fired == format!("{today}:100") {
            return;
        }
        self.store.limit_fired = tag;
        hooks::fire(
            &format!("limit-{level}"),
            &[
                ("DMS_NETD_DATE", today.to_string()),
                ("DMS_NETD_USED_BYTES", used.to_string()),
                ("DMS_NETD_LIMIT_BYTES", self.limit_bytes.to_string()),
                ("DMS_NETD_NETWORK", self.network.clone()),
            ],
        );
    }

    fn prune(&mut self) {
        let cutoff = Local::now()
            .date_naive()
            .checked_sub_days(ChronoDays::new(self.opts.keep_days))
            .map(|d| d.format("%Y-%m-%d").to_string());
        if let Some(c) = cutoff {
            usage::prune(&mut self.store.days, &c);
        }
    }

    fn save(&mut self) {
        self.prune();
        self.store.version = 1;
        self.store.boot_id = self.boot_id.clone();
        save_store(&self.store_path, &self.store);
        self.unsaved = 0;
        self.saved_at = Instant::now();
    }

    fn state_json(&self) -> Vec<u8> {
        let today = Self::today();
        let online = self.prev.is_some();
        let iface_name = self.prev.as_ref().map(|p| p.iface.as_str()).unwrap_or("");
        let state = State {
            version: 1,
            ts_ms: now_ms(),
            interval_ms: self.opts.interval.as_millis() as u64,
            online,
            iface: iface_name,
            wireless: online && self.wireless,
            network: &self.network,
            rx_bps: self.rx_bps,
            tx_bps: self.tx_bps,
            today: &today,
            days: &self.store.days,
            apps_now: &self.apps_now,
            limit_bytes: self.limit_bytes,
            data_saver: self.limit_bytes > 0 && self.store.days.get(&today).is_some_and(|d| d.rx + d.tx >= self.limit_bytes),
        };
        serde_json::to_vec(&state).unwrap_or_default()
    }

    fn publish(&self) {
        if let Err(e) = write_atomic(&self.state_path, &self.state_json()) {
            eprintln!("dms-netd: cannot write {}: {e}", self.state_path.display());
        }
    }

    fn run(&mut self, stop: &AtomicBool) {
        self.prune();
        while !stop.load(Ordering::Relaxed) {
            let started = Instant::now();
            self.sample();
            if self.unsaved > 0 && (self.unsaved >= SAVE_AFTER_BYTES || self.saved_at.elapsed() >= SAVE_EVERY) {
                self.save();
            }
            self.publish();
            // Sleep in short steps so a stop signal is handled within ~100 ms.
            let deadline = started + self.opts.interval;
            while !stop.load(Ordering::Relaxed) {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                thread::sleep((deadline - now).min(Duration::from_millis(100)));
            }
        }
        self.save();
        // Remove live state so the plugin falls back to its own sampling at once.
        let _ = fs::remove_file(&self.state_path);
    }
}

fn main() {
    let opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("dms-netd: {e}");
            std::process::exit(2);
        }
    };

    if let Some(from) = opts.import.clone() {
        if let Err(e) = import(&data_path(), &from) {
            eprintln!("dms-netd: import failed: {e}");
            std::process::exit(1);
        }
        return;
    }

    let print = opts.print;
    let mut d = Daemon::new(opts);
    if print {
        d.sample();
        thread::sleep(Duration::from_millis(500));
        d.sample();
        println!("{}", String::from_utf8_lossy(&d.state_json()));
        return;
    }

    let stop = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT, signal_hook::consts::SIGHUP] {
        if let Err(e) = signal_hook::flag::register(sig, Arc::clone(&stop)) {
            eprintln!("dms-netd: cannot handle signal {sig}: {e}");
        }
    }
    d.run(&stop);
}
