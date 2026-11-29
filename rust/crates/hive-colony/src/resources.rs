//! Runtime resource monitor: sampling shape, health verdict and rolling
//! history.
//!
//! Trace: RT-11. Parity: `framework/host/runtime_resources.py`
//! (`ResourceMonitor`, `_classify`, thresholds) and `runtime_health.py`
//! (re-exported from `hive-foundation`).
//!
//! Process enumeration is host-owned: the sampler is injected (the upstream
//! `psutil` walk is not portable through this crate's dependency set). The
//! deterministic parts — verdict classification, threshold resolution, the
//! bounded rolling history and the rollup — live here so they can be tested
//! without a process tree.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{LazyLock, Mutex};

use serde_json::{Map, Value};

/// Rolling history depth default (`HIVE_RESOURCE_HISTORY`).
pub const DEFAULT_HISTORY_MAX: usize = 480;
/// Sampler cadence default (`HIVE_RESOURCE_INTERVAL_S`).
pub const DEFAULT_SAMPLE_INTERVAL_S: f64 = 15.0;

/// Worst-of-dimensions health verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    Unknown,
    Ok,
    Warn,
    Critical,
}

impl Verdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Critical => "critical",
        }
    }
}

impl std::fmt::Display for Verdict {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// System memory fields (rounded MiB like upstream).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemMemory {
    pub total_mb: Option<f64>,
    pub used_mb: Option<f64>,
    pub avail_mb: Option<f64>,
    pub pct: Option<f64>,
}

/// One Hive component bucket.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComponentUsage {
    pub rss_mb: f64,
    pub cpu_pct: f64,
    pub procs: u32,
}

/// Chrome renderer aggregate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChromeUsage {
    pub renderers: u32,
    pub rss_mb: f64,
}

/// One resource snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct ResourceSample {
    pub ts: f64,
    pub system: SystemMemory,
    pub components: BTreeMap<String, ComponentUsage>,
    pub chrome: ChromeUsage,
    pub context: Map<String, Value>,
    pub verdict: Verdict,
    pub reasons: Vec<String>,
}

impl ResourceSample {
    /// A sample with no measurements (lets tests inject only what they check).
    #[must_use]
    pub fn empty(ts: f64) -> Self {
        Self {
            ts,
            system: SystemMemory::default(),
            components: BTreeMap::new(),
            chrome: ChromeUsage::default(),
            context: Map::new(),
            verdict: Verdict::Ok,
            reasons: Vec::new(),
        }
    }
}

/// Health thresholds.
#[derive(Clone, Debug, PartialEq)]
pub struct Thresholds {
    pub warn_avail_frac: f64,
    pub crit_avail_frac: f64,
    pub warn_renderers: u32,
    pub crit_renderers: u32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            warn_avail_frac: 0.25,
            crit_avail_frac: 0.15,
            warn_renderers: 45,
            crit_renderers: 60,
        }
    }
}

/// Worst-of-dimensions classification with human reasons.
///
/// Memory compares available against fractions of total so a small VM and a
/// large desktop use the same relative pressure signal. Renderers are an
/// absolute headcount.
pub fn classify(sample: &ResourceSample, thresholds: &Thresholds) -> (Verdict, Vec<String>) {
    let mut reasons = Vec::new();
    let mut worst = Verdict::Ok;

    let mut bump = |level: Verdict, reason: String| {
        reasons.push(reason);
        if level > worst {
            worst = level;
        }
    };

    if let (Some(avail), Some(total)) = (sample.system.avail_mb, sample.system.total_mb)
        && total > 0.0
    {
        let warn_threshold = total * thresholds.warn_avail_frac;
        let crit_threshold = total * thresholds.crit_avail_frac;
        if avail < crit_threshold {
            bump(
                Verdict::Critical,
                format!(
                    "system available {avail:.0}MB < {crit_threshold:.0} ({:.0}% of {total:.0}MB total, critical)",
                    thresholds.crit_avail_frac * 100.0
                ),
            );
        } else if avail < warn_threshold {
            bump(
                Verdict::Warn,
                format!(
                    "system available {avail:.0}MB < {warn_threshold:.0} ({:.0}% of {total:.0}MB total, warn)",
                    thresholds.warn_avail_frac * 100.0
                ),
            );
        }
    }

    let renderers = sample.chrome.renderers;
    if renderers > thresholds.crit_renderers {
        bump(
            Verdict::Critical,
            format!(
                "{renderers} chrome renderers > {} (critical)",
                thresholds.crit_renderers
            ),
        );
    } else if renderers > thresholds.warn_renderers {
        bump(
            Verdict::Warn,
            format!(
                "{renderers} chrome renderers > {} (warn)",
                thresholds.warn_renderers
            ),
        );
    }

    (worst, reasons)
}

/// A compact history entry (the chart data the UI reads).
#[derive(Clone, Debug, PartialEq)]
pub struct CompactSample {
    pub ts: f64,
    pub verdict: Verdict,
    pub avail_mb: Option<f64>,
    pub sys_pct: Option<f64>,
    pub renderers: u32,
    pub chrome_rss_mb: f64,
    pub hive_rss_mb: f64,
    pub comp_rss_mb: BTreeMap<String, f64>,
    pub active_workers: Option<i64>,
}

/// Samples the runtime's resource footprint and keeps a rolling history.
#[derive(Debug)]
pub struct ResourceMonitor {
    thresholds: Thresholds,
    history_max: usize,
    history: VecDeque<CompactSample>,
    last: Option<ResourceSample>,
    last_verdict: Option<Verdict>,
    interval_s: f64,
}

impl Default for ResourceMonitor {
    fn default() -> Self {
        Self::new(Thresholds::default(), DEFAULT_HISTORY_MAX)
    }
}

impl ResourceMonitor {
    pub fn new(thresholds: Thresholds, history_max: usize) -> Self {
        Self {
            thresholds,
            history_max: history_max.max(1),
            history: VecDeque::new(),
            last: None,
            last_verdict: None,
            interval_s: DEFAULT_SAMPLE_INTERVAL_S,
        }
    }

    pub fn thresholds(&self) -> &Thresholds {
        &self.thresholds
    }

    /// Classify, store as current, and append a compact history entry.
    ///
    /// Returns the verdict transition when the verdict changed.
    pub fn record(&mut self, mut sample: ResourceSample) -> Option<(Verdict, Verdict)> {
        let (verdict, reasons) = classify(&sample, &self.thresholds);
        sample.verdict = verdict;
        sample.reasons = reasons;
        let compact = compact_of(&sample);
        self.history.push_back(compact);
        while self.history.len() > self.history_max {
            self.history.pop_front();
        }
        self.last = Some(sample);
        let previous = self.last_verdict;
        self.last_verdict = Some(verdict);
        match previous {
            Some(previous) if previous != verdict => Some((previous, verdict)),
            None => Some((Verdict::Unknown, verdict)),
            _ => None,
        }
    }

    /// The current (uncompacted) sample.
    pub fn last(&self) -> Option<&ResourceSample> {
        self.last.as_ref()
    }

    pub fn last_verdict(&self) -> Option<Verdict> {
        self.last_verdict
    }

    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Current sample + thresholds + a slice of compact history.
    ///
    /// `history_n = None` returns the full buffer; `Some(0)` returns none.
    pub fn snapshot(&self, history_n: Option<usize>) -> Value {
        let history: Vec<Value> = match history_n {
            None => self.history.iter().map(compact_to_value).collect(),
            Some(0) => Vec::new(),
            Some(n) => self
                .history
                .iter()
                .skip(self.history.len().saturating_sub(n))
                .map(compact_to_value)
                .collect(),
        };
        let total_mb = self.last.as_ref().and_then(|sample| sample.system.total_mb);
        let (warn_avail_mb, crit_avail_mb) = match total_mb {
            Some(total) if total > 0.0 => (
                (total * self.thresholds.warn_avail_frac).round(),
                (total * self.thresholds.crit_avail_frac).round(),
            ),
            _ => (
                self.thresholds.warn_avail_frac,
                self.thresholds.crit_avail_frac,
            ),
        };
        let mut thresholds = Map::new();
        thresholds.insert("warn_avail_mb".to_string(), Value::from(warn_avail_mb));
        thresholds.insert("crit_avail_mb".to_string(), Value::from(crit_avail_mb));
        thresholds.insert(
            "warn_avail_frac".to_string(),
            Value::from(self.thresholds.warn_avail_frac),
        );
        thresholds.insert(
            "crit_avail_frac".to_string(),
            Value::from(self.thresholds.crit_avail_frac),
        );
        thresholds.insert(
            "warn_renderers".to_string(),
            Value::from(self.thresholds.warn_renderers),
        );
        thresholds.insert(
            "crit_renderers".to_string(),
            Value::from(self.thresholds.crit_renderers),
        );

        let mut out = Map::new();
        out.insert("available".to_string(), Value::Bool(self.last.is_some()));
        out.insert("interval_s".to_string(), Value::from(self.interval_s));
        out.insert("thresholds".to_string(), Value::Object(thresholds));
        out.insert("history".to_string(), Value::Array(history));
        match &self.last {
            Some(sample) => {
                out.insert("ts".to_string(), Value::from(sample.ts));
                out.insert("system".to_string(), system_to_value(&sample.system));
                out.insert(
                    "components".to_string(),
                    components_to_value(&sample.components),
                );
                out.insert("chrome".to_string(), chrome_to_value(&sample.chrome));
                out.insert("context".to_string(), Value::Object(sample.context.clone()));
                out.insert(
                    "verdict".to_string(),
                    Value::String(sample.verdict.as_str().to_string()),
                );
                out.insert(
                    "reasons".to_string(),
                    Value::Array(sample.reasons.iter().cloned().map(Value::String).collect()),
                );
            }
            None => {
                out.insert("verdict".to_string(), Value::String("unknown".to_string()));
            }
        }
        Value::Object(out)
    }

    /// Compact health summary for folding into `/api/health`.
    pub fn rollup(&self) -> Value {
        let mut out = Map::new();
        match &self.last {
            Some(sample) => {
                out.insert(
                    "verdict".to_string(),
                    Value::String(sample.verdict.as_str().to_string()),
                );
                out.insert(
                    "avail_mb".to_string(),
                    sample
                        .system
                        .avail_mb
                        .map(Value::from)
                        .unwrap_or(Value::Null),
                );
                out.insert(
                    "renderers".to_string(),
                    Value::from(sample.chrome.renderers),
                );
            }
            None => {
                out.insert("verdict".to_string(), Value::String("unknown".to_string()));
            }
        }
        Value::Object(out)
    }
}

fn compact_of(sample: &ResourceSample) -> CompactSample {
    let hive_rss = sample
        .components
        .values()
        .map(|component| component.rss_mb)
        .sum::<f64>();
    let comp_rss: BTreeMap<String, f64> = sample
        .components
        .iter()
        .map(|(name, component)| (name.clone(), round1(component.rss_mb)))
        .collect();
    CompactSample {
        ts: sample.ts,
        verdict: sample.verdict,
        avail_mb: sample.system.avail_mb,
        sys_pct: sample.system.pct,
        renderers: sample.chrome.renderers,
        chrome_rss_mb: round1(sample.chrome.rss_mb),
        hive_rss_mb: round1(hive_rss),
        comp_rss_mb: comp_rss,
        active_workers: sample.context.get("active_workers").and_then(Value::as_i64),
    }
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn number_or_null(value: Option<f64>) -> Value {
    value.map(Value::from).unwrap_or(Value::Null)
}

fn system_to_value(system: &SystemMemory) -> Value {
    let mut map = Map::new();
    map.insert("total_mb".to_string(), number_or_null(system.total_mb));
    map.insert("used_mb".to_string(), number_or_null(system.used_mb));
    map.insert("avail_mb".to_string(), number_or_null(system.avail_mb));
    map.insert("pct".to_string(), number_or_null(system.pct));
    Value::Object(map)
}

fn components_to_value(components: &BTreeMap<String, ComponentUsage>) -> Value {
    let mut out = Map::new();
    for (name, component) in components {
        let mut map = Map::new();
        map.insert("rss_mb".to_string(), Value::from(round1(component.rss_mb)));
        map.insert(
            "cpu_pct".to_string(),
            Value::from(round1(component.cpu_pct)),
        );
        map.insert("procs".to_string(), Value::from(component.procs));
        out.insert(name.clone(), Value::Object(map));
    }
    Value::Object(out)
}

fn chrome_to_value(chrome: &ChromeUsage) -> Value {
    let mut map = Map::new();
    map.insert("renderers".to_string(), Value::from(chrome.renderers));
    map.insert("rss_mb".to_string(), Value::from(round1(chrome.rss_mb)));
    Value::Object(map)
}

fn compact_to_value(compact: &CompactSample) -> Value {
    let mut map = Map::new();
    map.insert("ts".to_string(), Value::from(compact.ts));
    map.insert(
        "verdict".to_string(),
        Value::String(compact.verdict.as_str().to_string()),
    );
    map.insert("avail_mb".to_string(), number_or_null(compact.avail_mb));
    map.insert("sys_pct".to_string(), number_or_null(compact.sys_pct));
    map.insert("renderers".to_string(), Value::from(compact.renderers));
    map.insert(
        "chrome_rss_mb".to_string(),
        Value::from(compact.chrome_rss_mb),
    );
    map.insert("hive_rss_mb".to_string(), Value::from(compact.hive_rss_mb));
    let comp: Map<String, Value> = compact
        .comp_rss_mb
        .iter()
        .map(|(name, value)| (name.clone(), Value::from(*value)))
        .collect();
    map.insert("comp_rss_mb".to_string(), Value::Object(comp));
    map.insert(
        "active_workers".to_string(),
        compact
            .active_workers
            .map(Value::from)
            .unwrap_or(Value::Null),
    );
    Value::Object(map)
}

static GLOBAL_MONITOR: LazyLock<Mutex<ResourceMonitor>> =
    LazyLock::new(|| Mutex::new(ResourceMonitor::default()));

fn global() -> std::sync::MutexGuard<'static, ResourceMonitor> {
    GLOBAL_MONITOR
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// Record a sample on the process-wide monitor.
pub fn record_resource_sample(sample: ResourceSample) -> Option<(Verdict, Verdict)> {
    global().record(sample)
}

/// Snapshot of the process-wide monitor.
pub fn resource_snapshot(history_n: Option<usize>) -> Value {
    global().snapshot(history_n)
}

/// Rollup of the process-wide monitor.
pub fn resource_rollup() -> Value {
    global().rollup()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(avail: f64, total: f64, renderers: u32) -> ResourceSample {
        ResourceSample {
            system: SystemMemory {
                total_mb: Some(total),
                avail_mb: Some(avail),
                ..SystemMemory::default()
            },
            chrome: ChromeUsage {
                renderers,
                rss_mb: 0.0,
            },
            ..ResourceSample::empty(1.0)
        }
    }

    #[test]
    fn classify_ok_when_healthy() {
        let (verdict, reasons) = classify(&sample(8000.0, 16000.0, 3), &Thresholds::default());
        assert_eq!(verdict, Verdict::Ok);
        assert!(reasons.is_empty());
    }

    #[test]
    fn classify_memory_fractions_scale() {
        // 16 GiB desktop: warn under 4 GiB, critical under 2.4 GiB.
        let thresholds = Thresholds::default();
        assert_eq!(
            classify(&sample(2000.0, 16000.0, 0), &thresholds).0,
            Verdict::Critical
        );
        assert_eq!(
            classify(&sample(3800.0, 16000.0, 0), &thresholds).0,
            Verdict::Warn
        );
        // 4 GiB sandbox: warn under 1 GiB.
        assert_eq!(
            classify(&sample(900.0, 4000.0, 0), &thresholds).0,
            Verdict::Warn
        );
    }

    #[test]
    fn classify_renderers_is_strict_headcount() {
        let thresholds = Thresholds::default();
        assert_eq!(
            classify(&sample(8000.0, 16000.0, 45), &thresholds).0,
            Verdict::Ok
        );
        assert_eq!(
            classify(&sample(8000.0, 16000.0, 46), &thresholds).0,
            Verdict::Warn
        );
        assert_eq!(
            classify(&sample(8000.0, 16000.0, 61), &thresholds).0,
            Verdict::Critical
        );
    }

    #[test]
    fn worst_of_dimensions_wins() {
        let (verdict, reasons) = classify(&sample(2000.0, 16000.0, 50), &Thresholds::default());
        assert_eq!(verdict, Verdict::Critical);
        assert_eq!(reasons.len(), 2);
    }

    #[test]
    fn record_keeps_bounded_history_and_reports_transitions() {
        let mut monitor = ResourceMonitor::new(Thresholds::default(), 2);
        assert_eq!(
            monitor.record(sample(8000.0, 16000.0, 0)),
            Some((Verdict::Unknown, Verdict::Ok))
        );
        assert_eq!(monitor.record(sample(8000.0, 16000.0, 0)), None);
        assert_eq!(
            monitor.record(sample(2000.0, 16000.0, 0)),
            Some((Verdict::Ok, Verdict::Critical))
        );
        assert_eq!(monitor.history_len(), 2);
    }

    #[test]
    fn snapshot_before_sample_is_unknown() {
        let monitor = ResourceMonitor::default();
        let snapshot = monitor.snapshot(Some(0));
        assert_eq!(snapshot.get("available"), Some(&Value::Bool(false)));
        assert_eq!(snapshot.get("verdict"), Some(&Value::from("unknown")));
        assert_eq!(
            monitor.rollup().get("verdict"),
            Some(&Value::from("unknown"))
        );
    }

    #[test]
    fn snapshot_resolves_absolute_thresholds_and_slices_history() {
        let mut monitor = ResourceMonitor::new(Thresholds::default(), 10);
        for index in 0..3 {
            let mut s = sample(8000.0, 16000.0, 0);
            s.ts = index as f64;
            monitor.record(s);
        }
        let snapshot = monitor.snapshot(Some(2));
        let history = snapshot
            .get("history")
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("history"));
        assert_eq!(history.len(), 2);
        let thresholds = snapshot
            .get("thresholds")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("thresholds"));
        assert_eq!(thresholds.get("warn_avail_mb"), Some(&Value::from(4000.0)));
        assert_eq!(thresholds.get("crit_avail_mb"), Some(&Value::from(2400.0)));
    }

    #[test]
    fn compact_history_carries_component_rss_and_workers() {
        let mut monitor = ResourceMonitor::new(Thresholds::default(), 10);
        let mut s = sample(8000.0, 16000.0, 2);
        s.components.insert(
            "hive_serve".to_string(),
            ComponentUsage {
                rss_mb: 120.44,
                cpu_pct: 5.0,
                procs: 1,
            },
        );
        s.context
            .insert("active_workers".to_string(), Value::from(3));
        monitor.record(s);
        let snapshot = monitor.snapshot(None);
        let entry = snapshot
            .get("history")
            .and_then(Value::as_array)
            .and_then(|history| history.first())
            .unwrap_or_else(|| panic!("entry"));
        assert_eq!(entry.get("hive_rss_mb"), Some(&Value::from(120.4)));
        assert_eq!(entry.get("active_workers"), Some(&Value::from(3)));
        let comp = entry
            .get("comp_rss_mb")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("comp"));
        assert_eq!(comp.get("hive_serve"), Some(&Value::from(120.4)));
    }

    #[test]
    fn global_monitor_records() {
        // The global monitor is process-wide; only assert the shape, not the
        // specific verdict, so parallel tests cannot interfere.
        let snapshot = resource_snapshot(Some(0));
        assert!(snapshot.get("thresholds").is_some());
    }
}
