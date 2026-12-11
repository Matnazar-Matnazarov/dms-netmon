//! Per-application TCP traffic without root: the kernel's sock_diag netlink interface
//! reports byte counters (tcp_info) for every TCP socket, and /proc/<pid>/fd maps a
//! socket's inode to the process that holds it (readable for the user's own processes).
//!
//! Limits, by design of this unprivileged method:
//! - TCP only. UDP traffic (QUIC/HTTP3 in browsers, games, calls) is not seen here; the
//!   daemon reports it as the difference between the interface total and the apps.
//! - A connection that opens and closes between two samples is missed.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::mem::size_of;

const NETLINK_SOCK_DIAG: i32 = 4;
const SOCK_DIAG_BY_FAMILY: u16 = 20;
const INET_DIAG_INFO: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLMSG_ERROR: u16 = 2;

/// Offsets inside the kernel's `struct tcp_info` (stable ABI, appended-only).
const TCPI_BYTES_ACKED: usize = 120;
const TCPI_BYTES_RECEIVED: usize = 128;

/// One TCP socket's lifetime byte counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SockBytes {
    pub inode: u32,
    pub sent: u64,
    pub received: u64,
}

#[repr(C)]
struct NlMsgHdr {
    len: u32,
    kind: u16,
    flags: u16,
    seq: u32,
    pid: u32,
}

#[repr(C)]
struct InetDiagReqV2 {
    family: u8,
    protocol: u8,
    ext: u8,
    pad: u8,
    states: u32,
    // inet_diag_sockid: all zero = match everything
    sport: u16,
    dport: u16,
    src: [u32; 4],
    dst: [u32; 4],
    ifindex: u32,
    cookie: [u32; 2],
}

struct Fd(i32);
impl Drop for Fd {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

fn is_loopback(family: u8, dst: &[u8]) -> bool {
    match family {
        f if f == libc::AF_INET as u8 => dst[0] == 127,
        _ => {
            // ::1, or IPv4-mapped 127.x.x.x
            dst[..15].iter().all(|&b| b == 0) && dst[15] == 1 || (dst[..10].iter().all(|&b| b == 0) && dst[10] == 0xff && dst[11] == 0xff && dst[12] == 127)
        }
    }
}

/// Parses one netlink datagram of inet_diag replies. Returns false at the end of the dump.
fn parse(buf: &[u8], out: &mut Vec<SockBytes>) -> Result<bool, String> {
    let mut off = 0;
    while off + size_of::<NlMsgHdr>() <= buf.len() {
        let len = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        let kind = u16::from_ne_bytes(buf[off + 4..off + 6].try_into().unwrap());
        if len < size_of::<NlMsgHdr>() || off + len > buf.len() {
            return Err("truncated netlink message".into());
        }
        match kind {
            NLMSG_DONE => return Ok(false),
            NLMSG_ERROR => {
                let code = i32::from_ne_bytes(buf[off + 16..off + 20].try_into().unwrap());
                return Err(format!("sock_diag error {}", io::Error::from_raw_os_error(-code)));
            }
            SOCK_DIAG_BY_FAMILY => {
                let msg = &buf[off + 16..off + len];
                // inet_diag_msg: family(1) state(1) timer(1) retrans(1) sockid(48) expires rqueue wqueue uid inode
                if msg.len() >= 72 {
                    let family = msg[0];
                    let dst = &msg[24..40];
                    let inode = u32::from_ne_bytes(msg[68..72].try_into().unwrap());
                    if inode != 0 && !is_loopback(family, dst) {
                        let mut a = 72;
                        while a + 4 <= msg.len() {
                            let alen = u16::from_ne_bytes(msg[a..a + 2].try_into().unwrap()) as usize;
                            let akind = u16::from_ne_bytes(msg[a + 2..a + 4].try_into().unwrap());
                            if alen < 4 || a + alen > msg.len() {
                                break;
                            }
                            if akind == INET_DIAG_INFO {
                                let info = &msg[a + 4..a + alen];
                                if info.len() >= TCPI_BYTES_RECEIVED + 8 {
                                    let sent = u64::from_ne_bytes(info[TCPI_BYTES_ACKED..TCPI_BYTES_ACKED + 8].try_into().unwrap());
                                    let received = u64::from_ne_bytes(info[TCPI_BYTES_RECEIVED..TCPI_BYTES_RECEIVED + 8].try_into().unwrap());
                                    out.push(SockBytes { inode, sent, received });
                                }
                            }
                            a += (alen + 3) & !3;
                        }
                    }
                }
            }
            _ => {}
        }
        off += (len + 3) & !3;
    }
    Ok(true)
}

fn dump_family(family: u8, out: &mut Vec<SockBytes>) -> Result<(), String> {
    let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, NETLINK_SOCK_DIAG) };
    if fd < 0 {
        return Err(format!("netlink socket: {}", io::Error::last_os_error()));
    }
    let fd = Fd(fd);

    let req_len = size_of::<NlMsgHdr>() + size_of::<InetDiagReqV2>();
    let hdr = NlMsgHdr { len: req_len as u32, kind: SOCK_DIAG_BY_FAMILY, flags: (libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16, seq: 1, pid: 0 };
    let req = InetDiagReqV2 {
        family,
        protocol: libc::IPPROTO_TCP as u8,
        ext: 1 << (INET_DIAG_INFO - 1),
        pad: 0,
        states: !0, // all states
        sport: 0,
        dport: 0,
        src: [0; 4],
        dst: [0; 4],
        ifindex: 0,
        cookie: [0; 2],
    };
    let mut msg = Vec::with_capacity(req_len);
    // SAFETY: both are plain #[repr(C)] structs of integers.
    unsafe {
        msg.extend_from_slice(std::slice::from_raw_parts(&hdr as *const _ as *const u8, size_of::<NlMsgHdr>()));
        msg.extend_from_slice(std::slice::from_raw_parts(&req as *const _ as *const u8, size_of::<InetDiagReqV2>()));
    }
    let sent = unsafe { libc::send(fd.0, msg.as_ptr() as *const libc::c_void, msg.len(), 0) };
    if sent < 0 {
        return Err(format!("netlink send: {}", io::Error::last_os_error()));
    }

    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = unsafe { libc::recv(fd.0, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("netlink recv: {e}"));
        }
        if n == 0 || !parse(&buf[..n as usize], out)? {
            return Ok(());
        }
    }
}

/// Every non-loopback TCP socket on the host's network namespace, IPv4 and IPv6.
pub fn tcp_sockets() -> Result<Vec<SockBytes>, String> {
    let mut out = Vec::new();
    dump_family(libc::AF_INET as u8, &mut out)?;
    dump_family(libc::AF_INET6 as u8, &mut out)?;
    Ok(out)
}

/// Socket inode -> application name, for the processes this user can inspect.
pub fn socket_owners() -> HashMap<u32, String> {
    let mut map = HashMap::new();
    let Ok(procs) = fs::read_dir("/proc") else { return map };
    for p in procs.flatten() {
        let name = p.file_name();
        let Some(pid) = name.to_str().filter(|s| s.bytes().all(|b| b.is_ascii_digit())) else { continue };
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        let mut app: Option<String> = None;
        for fd in fds.flatten() {
            let Ok(target) = fs::read_link(fd.path()) else { continue };
            let t = target.to_string_lossy();
            let Some(inode) = t.strip_prefix("socket:[").and_then(|s| s.strip_suffix(']')).and_then(|s| s.parse::<u32>().ok()) else { continue };
            let app = app.get_or_insert_with(|| app_name(pid));
            map.insert(inode, app.clone());
        }
    }
    map
}

/// Groups a browser's or an IDE's many helper processes under one name.
pub fn normalize_app(comm: &str) -> String {
    let c = comm.trim();
    let lower = c.to_ascii_lowercase();
    for (needle, name) in [
        ("chrome", "Chrome"),
        ("chromium", "Chromium"),
        ("firefox", "Firefox"),
        ("telegram", "Telegram"),
        ("code", "VS Code"),
        ("cursor", "Cursor"),
        ("discord", "Discord"),
        ("slack", "Slack"),
        ("docker", "Docker"),
        ("containerd", "Docker"),
    ] {
        if lower == needle || lower.starts_with(&format!("{needle}_")) || lower.starts_with(&format!("{needle} ")) {
            return name.to_string();
        }
    }
    if lower.starts_with("chrome") {
        return "Chrome".into();
    }
    c.to_string()
}

fn app_name(pid: &str) -> String {
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    let n = normalize_app(&comm);
    if n.is_empty() {
        "unknown".into()
    } else {
        n
    }
}

/// How often the costly /proc/*/fd walk may run. Traffic on sockets not yet mapped to an
/// app waits in `pending` until the next walk, so it is attributed late, not lost.
pub const OWNER_RESCAN: std::time::Duration = std::time::Duration::from_secs(15);

/// Turns successive socket snapshots into per-app byte deltas.
#[derive(Default)]
pub struct AppMeter {
    last: HashMap<u32, (u64, u64)>,
    owners: HashMap<u32, String>,
    pending: HashMap<u32, (u64, u64)>,
    rescanned_at: Option<std::time::Instant>,
    primed: bool,
}

impl AppMeter {
    /// Returns (app, sent delta, received delta) since the previous call. The first call
    /// only records a baseline: traffic before the daemon started is not attributed.
    pub fn sample(&mut self, socks: &[SockBytes], resolve: impl FnOnce() -> HashMap<u32, String>) -> Vec<(String, u64, u64)> {
        self.sample_at(socks, resolve, std::time::Instant::now())
    }

    pub fn sample_at(&mut self, socks: &[SockBytes], resolve: impl FnOnce() -> HashMap<u32, String>, now: std::time::Instant) -> Vec<(String, u64, u64)> {
        let mut per_app: HashMap<String, (u64, u64)> = HashMap::new();
        let mut next = HashMap::with_capacity(socks.len());
        for s in socks {
            let (ps, pr) = match self.last.get(&s.inode) {
                Some(&p) => p,
                // A socket born after the baseline: everything it moved is new.
                None if self.primed => (0, 0),
                None => (s.sent, s.received),
            };
            next.insert(s.inode, (s.sent, s.received));
            let (ds, dr) = (s.sent.saturating_sub(ps), s.received.saturating_sub(pr));
            if ds == 0 && dr == 0 {
                continue;
            }
            match self.owners.get(&s.inode) {
                Some(app) => {
                    let e = per_app.entry(app.clone()).or_default();
                    e.0 += ds;
                    e.1 += dr;
                }
                None => {
                    let e = self.pending.entry(s.inode).or_default();
                    e.0 += ds;
                    e.1 += dr;
                }
            }
        }
        self.last = next;
        self.primed = true;

        // Map waiting sockets to apps, at most once per OWNER_RESCAN.
        let due = self.rescanned_at.is_none_or(|t| now.duration_since(t) >= OWNER_RESCAN);
        if !self.pending.is_empty() && due {
            self.owners = resolve();
            self.rescanned_at = Some(now);
            for (inode, (ds, dr)) in self.pending.drain() {
                let app = self.owners.get(&inode).cloned().unwrap_or_else(|| "other".into());
                let e = per_app.entry(app).or_default();
                e.0 += ds;
                e.1 += dr;
            }
            // Forget owners of sockets that are gone, so the map does not grow forever.
            let live = &self.last;
            self.owners.retain(|inode, _| live.contains_key(inode));
        }
        let mut v: Vec<_> = per_app.into_iter().map(|(a, (s, r))| (a, s, r)).collect();
        v.sort();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owners() -> HashMap<u32, String> {
        HashMap::from([(1, "Chrome".to_string()), (2, "Telegram".to_string())])
    }

    #[test]
    fn meter_baselines_then_counts_deltas() {
        let mut m = AppMeter::default();
        let first = [SockBytes { inode: 1, sent: 100, received: 1000 }];
        assert!(m.sample(&first, owners).is_empty(), "first sample is only a baseline");
        m.rescanned_at = None; // let the next sample map owners at once

        let second = [
            SockBytes { inode: 1, sent: 150, received: 1600 },
            SockBytes { inode: 2, sent: 10, received: 20 }, // new socket: counted fully
        ];
        let d = m.sample(&second, owners);
        assert_eq!(d, vec![("Chrome".into(), 50, 600), ("Telegram".into(), 10, 20)]);

        // Socket 1 closed, 2 idle: nothing new.
        let third = [SockBytes { inode: 2, sent: 10, received: 20 }];
        assert!(m.sample(&third, owners).is_empty());
    }

    #[test]
    fn unmapped_traffic_waits_for_rescan_then_lands() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let mut m = AppMeter::default();
        m.sample_at(&[], HashMap::new, t0);
        // First unknown socket: rescan is due, maps it.
        let d = m.sample_at(&[SockBytes { inode: 1, sent: 1, received: 1 }], owners, t0);
        assert_eq!(d, vec![("Chrome".into(), 1, 1)]);
        // New socket 2 a second later: rescan not due, traffic waits.
        let socks = [SockBytes { inode: 1, sent: 1, received: 1 }, SockBytes { inode: 2, sent: 5, received: 7 }];
        assert!(m.sample_at(&socks, || panic!("must not rescan yet"), t0 + Duration::from_secs(1)).is_empty());
        // After OWNER_RESCAN it is attributed.
        let d = m.sample_at(&socks, owners, t0 + OWNER_RESCAN + Duration::from_secs(1));
        assert_eq!(d, vec![("Telegram".into(), 5, 7)]);
    }

    #[test]
    fn unknown_owner_is_other() {
        let mut m = AppMeter::default();
        m.sample(&[], HashMap::new);
        let d = m.sample(&[SockBytes { inode: 9, sent: 1, received: 2 }], HashMap::new);
        assert_eq!(d, vec![("other".into(), 1, 2)]);
    }

    #[test]
    fn groups_helpers() {
        assert_eq!(normalize_app("chrome\n"), "Chrome");
        assert_eq!(normalize_app("chrome_crashpad"), "Chrome");
        assert_eq!(normalize_app("Telegram"), "Telegram");
        assert_eq!(normalize_app("next-server"), "next-server");
    }

    #[test]
    fn loopback_detection() {
        let mut v4 = [0u8; 16];
        v4[0] = 127;
        assert!(is_loopback(libc::AF_INET as u8, &v4));
        v4[0] = 8;
        assert!(!is_loopback(libc::AF_INET as u8, &v4));
        let mut v6 = [0u8; 16];
        v6[15] = 1;
        assert!(is_loopback(libc::AF_INET6 as u8, &v6));
    }

    #[test]
    fn live_dump_works_unprivileged() {
        // Real kernel call: must not fail for a normal user.
        let socks = tcp_sockets().expect("sock_diag dump");
        assert!(socks.iter().all(|s| s.inode != 0));
    }
}
