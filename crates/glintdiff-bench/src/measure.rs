//! Timing samples with percentiles, and resident-set-size readings for the current process.

use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Summary of a set of timing samples, in milliseconds.
///
/// Percentiles use the nearest-rank method, so every reported value is one that was measured.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimingSummary {
    pub name: String,
    pub count: usize,
    pub min_ms: f64,
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

/// Raw timing samples for one named operation.
#[derive(Clone, Debug, Default)]
pub struct Samples {
    nanos: Vec<u64>,
}

impl Samples {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, elapsed: Duration) {
        self.nanos
            .push(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
    }

    pub fn len(&self) -> usize {
        self.nanos.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nanos.is_empty()
    }

    /// Summarises the samples, or returns `None` when there are none.
    pub fn summary(&self, name: &str) -> Option<TimingSummary> {
        if self.nanos.is_empty() {
            return None;
        }
        let mut sorted = self.nanos.clone();
        sorted.sort_unstable();
        let total: u128 = sorted.iter().map(|&n| u128::from(n)).sum();
        Some(TimingSummary {
            name: name.to_string(),
            count: sorted.len(),
            min_ms: nanos_to_ms(sorted[0]),
            mean_ms: (total as f64 / sorted.len() as f64) / 1e6,
            p50_ms: nanos_to_ms(percentile(&sorted, 50.0)),
            p95_ms: nanos_to_ms(percentile(&sorted, 95.0)),
            p99_ms: nanos_to_ms(percentile(&sorted, 99.0)),
            max_ms: nanos_to_ms(sorted[sorted.len() - 1]),
        })
    }
}

fn nanos_to_ms(nanos: u64) -> f64 {
    nanos as f64 / 1e6
}

/// Nearest-rank percentile of an ascending, non-empty slice.
pub fn percentile(sorted: &[u64], pct: f64) -> u64 {
    let rank = ((pct / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Median of a set of values (the lower middle one for an even count), or `None` when empty.
pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Some(sorted[(sorted.len() - 1) / 2])
}

/// Runs `f` and returns its result with the time it took.
pub fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let value = f();
    (value, start.elapsed())
}

/// Highest resident set size this process has reached so far, in bytes.
///
/// Read from `VmHWM` in `/proc/self/status`, so it exists on Linux only. Elsewhere this is
/// `None` and the runner measures the peak of the whole process from outside with
/// `/usr/bin/time`. Asking the system directly (`getrusage`) would need either `unsafe` or a
/// crate that changes the features of `libc` for both workspaces.
pub fn peak_rss_bytes() -> Option<u64> {
    parse_vm_hwm(&std::fs::read_to_string("/proc/self/status").ok()?)
}

/// Finds `VmHWM` (the peak resident set size, in kB) in the text of `/proc/<pid>/status`.
fn parse_vm_hwm(status: &str) -> Option<u64> {
    let value = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?;
    let kib: u64 = value.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kib.saturating_mul(1024))
}

/// Reads the peak resident set size of a finished process, in bytes, from what
/// `/usr/bin/time -l` (macOS, BSD) or `/usr/bin/time -v` (GNU) printed about it.
pub fn peak_rss_from_time_output(stderr: &str) -> Option<u64> {
    for line in stderr.lines() {
        let line = line.trim();
        // macOS: "  123456789  maximum resident set size" (bytes).
        if let Some(value) = line.strip_suffix("maximum resident set size") {
            return value.trim().parse().ok();
        }
        // GNU time: "Maximum resident set size (kbytes): 123456".
        if let Some(value) = line.strip_prefix("Maximum resident set size (kbytes):") {
            return value.trim().parse::<u64>().ok().map(|kib| kib * 1024);
        }
    }
    None
}

/// Resident set size of this process right now, in bytes, read with `ps`.
///
/// This starts a process, so call it between timed sections and never inside one. `None` when
/// `ps` is missing or its output cannot be read (Windows, for one).
pub fn current_rss_bytes() -> Option<u64> {
    if !cfg!(unix) {
        return None;
    }
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let kib: u64 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .ok()?;
    Some(kib.saturating_mul(1024))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(ms: &[u64]) -> Samples {
        let mut s = Samples::new();
        for &m in ms {
            s.push(Duration::from_millis(m));
        }
        s
    }

    #[test]
    fn empty_samples_have_no_summary() {
        assert!(Samples::new().summary("x").is_none());
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let values: Vec<u64> = (1..=100).collect();
        let summary = samples(&values).summary("scroll").unwrap();
        assert_eq!(summary.count, 100);
        assert_eq!(summary.min_ms, 1.0);
        assert_eq!(summary.p50_ms, 50.0);
        assert_eq!(summary.p95_ms, 95.0);
        assert_eq!(summary.p99_ms, 99.0);
        assert_eq!(summary.max_ms, 100.0);
        assert!((summary.mean_ms - 50.5).abs() < 1e-9);
    }

    #[test]
    fn a_single_stall_shows_in_the_tail_not_the_median() {
        let mut values = vec![2u64; 99];
        values.push(400);
        let summary = samples(&values).summary("switch").unwrap();
        assert_eq!(summary.p50_ms, 2.0);
        assert_eq!(summary.p99_ms, 2.0);
        assert_eq!(summary.max_ms, 400.0);
        let mut values = vec![2u64; 98];
        values.extend([400, 400]);
        assert_eq!(samples(&values).summary("switch").unwrap().p99_ms, 400.0);
    }

    #[test]
    fn single_sample_is_every_percentile() {
        let summary = samples(&[7]).summary("one").unwrap();
        assert_eq!(
            (
                summary.min_ms,
                summary.p50_ms,
                summary.p99_ms,
                summary.max_ms
            ),
            (7.0, 7.0, 7.0, 7.0)
        );
    }

    #[test]
    fn median_takes_the_lower_middle() {
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]), Some(2.0));
    }

    #[test]
    fn reads_the_peak_from_proc_status() {
        let status =
            "Name:\tbench\nVmPeak:\t  900000 kB\nVmHWM:\t   20480 kB\nVmRSS:\t   10240 kB\n";
        assert_eq!(parse_vm_hwm(status), Some(20480 * 1024));
        assert_eq!(parse_vm_hwm("Name:\tbench\nVmRSS:\t 1 kB\n"), None);
        assert_eq!(parse_vm_hwm("VmHWM:\t lots kB\n"), None);
    }

    #[test]
    fn reads_the_peak_from_both_time_formats() {
        let macos = "        0.42 real         0.20 user         0.05 sys\n           123456789  maximum resident set size\n";
        assert_eq!(peak_rss_from_time_output(macos), Some(123_456_789));
        let gnu = "\tMaximum resident set size (kbytes): 2048\n";
        assert_eq!(peak_rss_from_time_output(gnu), Some(2048 * 1024));
        assert_eq!(peak_rss_from_time_output("no such line"), None);
    }

    #[cfg(unix)]
    #[test]
    fn rss_readings_are_plausible() {
        let current = current_rss_bytes().expect("ps");
        assert!(current > 100 * 1024, "current RSS {current} bytes");
        // The in-process peak exists on Linux only.
        if cfg!(target_os = "linux") {
            let peak = peak_rss_bytes().expect("VmHWM");
            // Some slack: the two readings are not taken at the same instant.
            assert!(current <= peak + 16 * 1024 * 1024, "{current} > {peak}");
        } else {
            assert_eq!(peak_rss_bytes(), None);
        }
    }
}
