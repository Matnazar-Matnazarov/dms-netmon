//! Daily usage accounting. The JSON shape matches what the QML plugin stores, so the
//! plugin can read it as-is: `{ "YYYY-MM-DD": { rx, tx, networks: { name: { rx, tx } } } }`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traffic {
    #[serde(default)]
    pub rx: u64,
    #[serde(default)]
    pub tx: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Day {
    #[serde(default)]
    pub rx: u64,
    #[serde(default)]
    pub tx: u64,
    #[serde(default)]
    pub networks: BTreeMap<String, Traffic>,
    /// TCP traffic per application (see sockdiag.rs for what is and is not counted).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub apps: BTreeMap<String, Traffic>,
}

pub type Days = BTreeMap<String, Day>;

/// Adds traffic to one day and one network on that day.
pub fn add(days: &mut Days, date: &str, network: &str, rx: u64, tx: u64) {
    if rx == 0 && tx == 0 {
        return;
    }
    let day = days.entry(date.to_string()).or_default();
    day.rx += rx;
    day.tx += tx;
    let net = day.networks.entry(network.to_string()).or_default();
    net.rx += rx;
    net.tx += tx;
}

/// Adds one application's traffic to a day.
pub fn add_app(days: &mut Days, date: &str, app: &str, rx: u64, tx: u64) {
    if rx == 0 && tx == 0 {
        return;
    }
    let t = days.entry(date.to_string()).or_default().apps.entry(app.to_string()).or_default();
    t.rx += rx;
    t.tx += tx;
}

/// Drops days strictly before `cutoff` ("YYYY-MM-DD" sorts as text).
pub fn prune(days: &mut Days, cutoff: &str) {
    days.retain(|date, _| date.as_str() >= cutoff);
}

/// Merges days from another store. A day both stores know keeps the larger total,
/// so importing twice never double counts.
pub fn merge(into: &mut Days, from: Days) -> usize {
    let mut changed = 0;
    for (date, day) in from {
        match into.get(&date) {
            Some(existing) if existing.rx + existing.tx >= day.rx + day.tx => {}
            _ => {
                into.insert(date, day);
                changed += 1;
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_accumulates_day_and_network() {
        let mut d = Days::new();
        add(&mut d, "2026-12-11", "m", 10, 2);
        add(&mut d, "2026-12-11", "m", 5, 1);
        add(&mut d, "2026-12-11", "eno1", 1, 1);
        let day = &d["2026-12-11"];
        assert_eq!((day.rx, day.tx), (16, 4));
        assert_eq!(day.networks["m"], Traffic { rx: 15, tx: 3 });
        assert_eq!(day.networks["eno1"], Traffic { rx: 1, tx: 1 });
    }

    #[test]
    fn apps_accumulate_and_skip_empty_in_json() {
        let mut d = Days::new();
        add_app(&mut d, "2026-12-11", "Chrome", 10, 1);
        add_app(&mut d, "2026-12-11", "Chrome", 5, 1);
        assert_eq!(d["2026-12-11"].apps["Chrome"], Traffic { rx: 15, tx: 2 });
        let mut e = Days::new();
        add(&mut e, "2026-12-11", "m", 1, 1);
        assert!(!serde_json::to_string(&e).unwrap().contains("apps"));
    }

    #[test]
    fn add_ignores_zero_traffic() {
        let mut d = Days::new();
        add(&mut d, "2026-12-11", "m", 0, 0);
        assert!(d.is_empty());
    }

    #[test]
    fn prune_keeps_cutoff_and_later() {
        let mut d = Days::new();
        for k in ["2026-11-10", "2026-11-11", "2026-12-11"] {
            add(&mut d, k, "m", 1, 1);
        }
        prune(&mut d, "2026-11-11");
        assert_eq!(d.keys().collect::<Vec<_>>(), vec!["2026-11-11", "2026-12-11"]);
    }

    #[test]
    fn merge_is_idempotent_and_keeps_larger() {
        let mut a = Days::new();
        add(&mut a, "2026-12-10", "m", 100, 0);
        let mut b = Days::new();
        add(&mut b, "2026-12-10", "m", 50, 0);
        add(&mut b, "2026-12-09", "m", 7, 0);
        assert_eq!(merge(&mut a, b.clone()), 1);
        assert_eq!(merge(&mut a, b), 0);
        assert_eq!(a["2026-12-10"].rx, 100);
        assert_eq!(a["2026-12-09"].rx, 7);
    }

    #[test]
    fn reads_plugin_json_shape() {
        let json = r#"{"2026-12-11":{"rx":10,"tx":2,"networks":{"m":{"rx":10,"tx":2}}},"2026-11-30":{"rx":1,"tx":1}}"#;
        let d: Days = serde_json::from_str(json).unwrap();
        assert_eq!(d["2026-12-11"].networks["m"].rx, 10);
        assert!(d["2026-11-30"].networks.is_empty());
    }
}
