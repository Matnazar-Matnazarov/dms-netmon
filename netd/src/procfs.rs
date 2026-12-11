//! Parsers for the kernel's network tables. Pure functions over text, so they are testable.

use std::collections::HashMap;

/// Byte counters of one interface, as read from `/proc/net/dev`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counters {
    pub rx: u64,
    pub tx: u64,
}

/// Parses `/proc/net/dev` into interface name -> byte counters.
/// Lines that do not look like interface rows are skipped.
pub fn parse_net_dev(text: &str) -> HashMap<String, Counters> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || name.contains(' ') {
            continue;
        }
        let cols: Vec<&str> = rest.split_whitespace().collect();
        // rx: bytes packets errs drop fifo frame compressed multicast | tx: bytes ...
        if cols.len() < 9 {
            continue;
        }
        let (Ok(rx), Ok(tx)) = (cols[0].parse::<u64>(), cols[8].parse::<u64>()) else {
            continue;
        };
        out.insert(name.to_string(), Counters { rx, tx });
    }
    out
}

/// Interfaces that carry a default route (destination and mask 0), in table order.
pub fn default_route_ifaces(text: &str) -> Vec<String> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            (cols.len() > 7 && cols[1] == "00000000" && cols[7] == "00000000").then(|| cols[0].to_string())
        })
        .collect()
}

/// Bytes moved between two reads of a counter. A counter that went backwards was reset
/// (driver reload, interface re-created): count nothing rather than a bogus wrap.
pub fn counter_delta(prev: u64, cur: u64) -> u64 {
    cur.saturating_sub(prev)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NET_DEV: &str = "Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:  123456     100    0    0    0     0          0         0   123456     100    0    0    0     0       0          0
 wlan0: 11327833596 9000000 0 0 0 0 0 0 2557297375 4000000 0 0 0 0 0 0
docker0: 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0
";

    #[test]
    fn parses_net_dev_rows() {
        let m = parse_net_dev(NET_DEV);
        assert_eq!(m.len(), 3);
        assert_eq!(m["wlan0"], Counters { rx: 11327833596, tx: 2557297375 });
        assert_eq!(m["lo"], Counters { rx: 123456, tx: 123456 });
    }

    #[test]
    fn skips_garbage_lines() {
        let m = parse_net_dev("junk\nbad: 1 2\n");
        assert!(m.is_empty());
    }

    #[test]
    fn finds_default_routes() {
        let route = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
wlan0\t0001A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0
eno1\t00000000\t0100000A\t0003\t0\t0\t100\t00000000\t0\t0\t0
";
        assert_eq!(default_route_ifaces(route), vec!["wlan0", "eno1"]);
    }

    #[test]
    fn counter_reset_counts_nothing() {
        assert_eq!(counter_delta(100, 150), 50);
        assert_eq!(counter_delta(150, 100), 0);
    }
}
