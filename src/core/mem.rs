//! Process memory (RSS) instrumentation and phase timers.
//!
//! Works without extra crates:
//! * Windows: `K32GetProcessMemoryInfo` (kernel32) for working set / peak
//!   working set.
//! * Linux/other Unix: `/proc/self/status` (`VmRSS`, `VmHWM`); `0` when the
//!   file is unavailable.
//!
//! Phase timers are RAII guards: create one at the start of a phase and log
//! either on scope exit or explicitly via [`PhaseTimer::finish`]. Logging is a
//! no-op unless `REMOVE1C_TIMING=1` (or legacy `DT_TIMING=1`) is set. Output
//! goes to stderr and, when `REMOVE1C_TIMING_LOG` or `DT_TIMING_LOG` is set,
//! is appended to that file.

use std::time::{Duration, Instant};

/// Bytes per mebibyte (1024 * 1024).
pub const MIB: u64 = 1024 * 1024;

/// Current process working set (RSS) in bytes, or `0` if unavailable.
pub fn current_rss_bytes() -> u64 {
    sys::read().map(|(rss, _)| rss).unwrap_or(0)
}

/// Peak process working set (RSS) in bytes for the process lifetime, or `0`
/// if unavailable.
pub fn peak_rss_bytes() -> u64 {
    sys::read().map(|(_, peak)| peak).unwrap_or(0)
}

/// `(current_rss_bytes, peak_rss_bytes)` from a single OS query so the two
/// values are consistent with each other.
pub fn memory_counters() -> (u64, u64) {
    sys::read().unwrap_or((0, 0))
}

/// Format a byte count as mebibytes with one decimal (`"123.4"`).
pub fn mb_string(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / MIB as f64)
}

/// Signed delta of bytes formatted in MiB (`"+12.3"` / `"-4.0"`).
pub fn mb_delta_string(delta: i64) -> String {
    let mib = delta as f64 / MIB as f64;
    if mib >= 0.0 {
        format!("+{:.1}", mib)
    } else {
        format!("{:.1}", mib)
    }
}

/// True when a truthy env value is present (`"1"`, `"true"`, `"yes"`, `"on"`;
/// any non-empty value other than `"0"`/`"false"`/`"no"`/`"off"` counts as on
/// to stay compatible with the legacy `DT_TIMING` check that only tests
/// presence).
fn env_flag_on(value: Option<String>) -> bool {
    match value {
        None => false,
        Some(v) => {
            let t = v.trim().to_ascii_lowercase();
            !matches!(t.as_str(), "0" | "false" | "no" | "off")
        }
    }
}

/// True when `REMOVE1C_TIMING` or `DT_TIMING` enables timing output.
pub fn timing_enabled() -> bool {
    timing_enabled_from(|k| std::env::var(k).ok())
}

fn timing_enabled_from<F: Fn(&str) -> Option<String>>(lookup: F) -> bool {
    env_flag_on(lookup("REMOVE1C_TIMING")) || env_flag_on(lookup("DT_TIMING"))
}

/// Append a timing line to the log sink when timing is enabled.
///
/// Writes to stderr and, if `REMOVE1C_TIMING_LOG` (or `DT_TIMING_LOG`) is set,
/// appends the line to that file. No-op when timing is disabled.
pub fn timing_log(message: &str) {
    if !timing_enabled() {
        return;
    }
    log_enabled(message);
}

fn log_enabled(message: &str) {
    eprintln!("{}", message);
    let path = std::env::var("REMOVE1C_TIMING_LOG")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .or_else(|| {
            std::env::var("DT_TIMING_LOG")
                .ok()
                .filter(|p| !p.trim().is_empty())
        });
    if let Some(path) = path {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            use std::io::Write;
            let _ = writeln!(file, "{}", message);
        }
    }
}

/// Build the standard phase timing line.
pub fn format_phase_line(
    name: &str,
    elapsed_ms: f64,
    rss_before: u64,
    rss_after: u64,
    peak: u64,
) -> String {
    let delta = rss_after as i64 - rss_before as i64;
    format!(
        "timing phase={} ms={:.1} rss_delta_mb={} rss_mb={} peak_mb={}",
        name,
        elapsed_ms,
        mb_delta_string(delta),
        mb_string(rss_after),
        mb_string(peak)
    )
}

/// RAII phase timer that logs phase name, elapsed ms, RSS delta and peak RSS
/// on drop (when timing is enabled).
///
/// ```ignore
/// let _t = PhaseTimer::new("load.config");
/// // ... work ...
/// ```
///
/// Call [`PhaseTimer::finish`] to log at a specific point and read the elapsed
/// time; drop after `finish` does not log a second time.
pub struct PhaseTimer {
    name: String,
    started: Instant,
    rss_before: u64,
    enabled: bool,
    logged: bool,
}

impl PhaseTimer {
    /// Start a timer for `name` (logs only if timing is enabled).
    pub fn new(name: impl Into<String>) -> Self {
        let enabled = timing_enabled();
        let rss_before = if enabled {
            current_rss_bytes()
        } else {
            0
        };
        PhaseTimer {
            name: name.into(),
            started: Instant::now(),
            rss_before,
            enabled,
            logged: false,
        }
    }

    /// Alias for [`PhaseTimer::new`].
    pub fn start(name: impl Into<String>) -> Self {
        Self::new(name)
    }

    /// Phase name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Time elapsed since the timer was created.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Elapsed milliseconds since the timer was created.
    pub fn elapsed_ms(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.0
    }

    /// Log now (if enabled) and return elapsed milliseconds. Consumes the
    /// timer so `Drop` does not log again.
    pub fn finish(mut self) -> f64 {
        let ms = self.elapsed_ms();
        self.log_now(ms);
        ms
    }

    fn log_now(&mut self, ms: f64) {
        if !self.enabled || self.logged {
            return;
        }
        self.logged = true;
        let (rss_after, peak) = memory_counters();
        let line = format_phase_line(&self.name, ms, self.rss_before, rss_after, peak);
        log_enabled(&line);
    }
}

impl Drop for PhaseTimer {
    fn drop(&mut self) {
        if self.enabled && !self.logged {
            let ms = self.elapsed_ms();
            self.log_now(ms);
        }
    }
}

#[cfg(windows)]
mod sys {
    use core::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    /// Returns `(working_set_size, peak_working_set_size)` in bytes.
    pub fn read() -> Option<(u64, u64)> {
        let mut counters = ProcessMemoryCounters::default();
        let cb = core::mem::size_of::<ProcessMemoryCounters>() as u32;
        counters.cb = cb;
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, cb) };
        if ok == 0 {
            return None;
        }
        Some((
            counters.working_set_size as u64,
            counters.peak_working_set_size as u64,
        ))
    }
}

#[cfg(not(windows))]
mod sys {
    fn parse_kb(rest: &str) -> Option<u64> {
        let num = rest.split_whitespace().next()?;
        let kb: u64 = num.parse().ok()?;
        Some(kb.saturating_mul(1024))
    }

    /// Returns `(VmRSS, VmHWM)` from `/proc/self/status`, in bytes.
    pub fn read() -> Option<(u64, u64)> {
        let text = std::fs::read_to_string("/proc/self/status").ok()?;
        let mut rss = None;
        let mut hwm = None;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                rss = parse_kb(rest);
            } else if let Some(rest) = line.strip_prefix("VmHWM:") {
                hwm = parse_kb(rest);
            }
        }
        let rss = rss?;
        Some((rss, hwm.unwrap_or(rss)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_is_reasonable() {
        let rss = current_rss_bytes();
        let peak = peak_rss_bytes();
        let (r, p) = memory_counters();
        // Values move between calls; allow a generous tolerance.
        assert!(rss.abs_diff(r) <= 64 * MIB);
        assert!(peak.abs_diff(p) <= 64 * MIB);
        // On supported platforms the process always has some working set.
        #[cfg(any(windows, target_os = "linux"))]
        {
            assert!(rss > 0, "rss should be > 0");
            assert!(peak >= rss, "peak {} should be >= current {}", peak, rss);
            assert!(p >= r, "peak {} should be >= current {}", p, r);
        }
    }

    #[test]
    fn formatting_helpers() {
        assert_eq!(mb_string(0), "0.0");
        assert_eq!(mb_string(1024 * 1024), "1.0");
        assert_eq!(mb_string(1536 * 1024), "1.5");
        assert_eq!(mb_delta_string(0), "+0.0");
        assert_eq!(mb_delta_string(2 * 1024 * 1024), "+2.0");
        assert_eq!(mb_delta_string(-3 * 1024 * 1024), "-3.0");
        let line = format_phase_line("load.dt", 12.34, 100 * MIB, 110 * MIB, 120 * MIB);
        assert!(line.contains("phase=load.dt"));
        assert!(line.contains("ms=12.3"));
        assert!(line.contains("rss_delta_mb=+10.0"));
        assert!(line.contains("rss_mb=110.0"));
        assert!(line.contains("peak_mb=120.0"));
        let line2 = format_phase_line("x", 0.0, 100 * MIB, 50 * MIB, 100 * MIB);
        assert!(line2.contains("rss_delta_mb=-50.0"));
    }

    #[test]
    fn env_flag_parsing() {
        assert!(!env_flag_on(None));
        assert!(env_flag_on(Some("1".into())));
        assert!(env_flag_on(Some(" true ".into())));
        assert!(env_flag_on(Some("on".into())));
        assert!(!env_flag_on(Some("0".into())));
        assert!(!env_flag_on(Some("false".into())));
        assert!(!env_flag_on(Some("off".into())));
        assert!(!env_flag_on(Some("no".into())));
        assert!(env_flag_on(Some("anything".into())));
        assert!(timing_enabled_from(|k| {
            if k == "DT_TIMING" {
                Some("1".into())
            } else {
                None
            }
        }));
        assert!(!timing_enabled_from(|_| None));
        assert!(!timing_enabled_from(|k| {
            if k == "REMOVE1C_TIMING" {
                Some("0".into())
            } else {
                Some("0".into())
            }
        }));
    }

    #[test]
    fn phase_timer_measures_without_logging() {
        // Env flags are normally unset in tests; even if set, no panic/log check.
        let t = PhaseTimer::new("unit.test");
        assert_eq!(t.name(), "unit.test");
        let ms = t.elapsed_ms();
        assert!(ms >= 0.0);
        std::thread::sleep(Duration::from_millis(2));
        let finished = PhaseTimer::start("unit.finish").finish();
        assert!(finished >= 0.0);
        drop(t);
    }
}
