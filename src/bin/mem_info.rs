//! Memory/time probe for real infobases (W27-1 baseline tooling).
//!
//! Loads a base through the regular `api::Session` / meta loaders (read-only:
//! source files are never modified) and prints elapsed time and process RSS
//! before/after.
//!
//! Usage:
//!   mem_info [OPTIONS] <path>
//!
//! Options:
//!   --mode <full|config>       Load configuration only or full data
//!                              (default: full for .dt/.1CD, config for .cf)
//!   --kind <auto|1cd|dt|cf>    Force source kind (default: by extension/name)
//!   --config                   Alias for `--mode config`
//!   --full                     Alias for `--mode full`
//!   --help                     Show help
//!
//! `<path>` may be a `1Cv8.1CD`/`.dt`/`.cf` file or a directory containing
//! `1Cv8.1CD`. Environment `REMOVE1C_TIMING=1` (or `DT_TIMING=1`) also emits
//! the phase timing line to stderr / `REMOVE1C_TIMING_LOG` / `DT_TIMING_LOG`.
//!
//! Examples:
//!   mem_info C:\Users\victor\Documents\InfoBaseClone
//!   mem_info --mode config --kind 1cd C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD
//!   mem_info --mode config UATProf_2.2.31.1.cf
//!   mem_info --mode config UATProf_2.2.31.1_new_unlock.dt

use remove_1c::api::Session;
use remove_1c::core::mem::{
    mb_delta_string, mb_string, memory_counters, PhaseTimer, MIB,
};
use remove_1c::core::storage::{
    cache_budget, memory_status, storage_settings, MemoryPressure,
};
use remove_1c::startup::{init_storage_settings, is_cf_file, is_dt_file, resolve_base_source};
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: mem_info [--mode full|config] [--kind auto|1cd|dt|cf] [--config|--full] [--strict-memory] <path>

Loads a 1C infobase / configuration read-only and prints elapsed time and
process RSS (working set) before/after.

  --mode full|config   full data load or configuration metadata only
                       (default: full for .dt/.1CD, config for .cf)
  --kind auto|1cd|dt|cf  force source kind (default: auto)
  --config, --full     aliases for --mode config / --mode full
  --strict-memory      exit with code 3 if the hard memory limit is exceeded
                       (default: diagnostic only, exit 0)
  --help               show this help

Environment:
  REMOVE1C_TIMING=1 / DT_TIMING=1   enable phase timing log
  REMOVE1C_TIMING_LOG=<file>        append timing lines to a file
  REMOVE1C_STORAGE_MODE, REMOVE1C_MEMORY_LIMIT_MB, REMOVE1C_MEMORY_HARD_LIMIT_MB,
  REMOVE1C_PAGE_CACHE_MB, REMOVE1C_RAW_CACHE_MB, REMOVE1C_CACHE_DIR,
  REMOVE1C_FORMS_CACHE, REMOVE1C_CACHE_COMPRESSION, REMOVE1C_CACHE_MAX_MB
  storage settings; REMOVE1C_CONFIG=<storage.ini>; REMOVE1C_RAW_MODE=full|compact";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Full,
    Config,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    OneCd,
    Dt,
    Cf,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::OneCd => "1cd",
            Kind::Dt => "dt",
            Kind::Cf => "cf",
        }
    }
}

struct Args {
    path: PathBuf,
    mode: Option<Mode>,
    kind: Option<Kind>,
    strict_memory: bool,
}

fn parse_kind(value: &str) -> Result<Kind, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1cd" | "1c8.1cd" | "1cv8.1cd" => Ok(Kind::OneCd),
        "dt" => Ok(Kind::Dt),
        "cf" => Ok(Kind::Cf),
        other => Err(format!(
            "invalid --kind '{}': expected auto, 1cd, dt or cf",
            other
        )),
    }
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut path: Option<PathBuf> = None;
    let mut mode: Option<Mode> = None;
    let mut kind_arg: Option<String> = None;
    let mut strict_memory = false;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{}", USAGE);
                return Ok(None);
            }
            "--mode" => {
                let v = it
                    .next()
                    .ok_or_else(|| "--mode requires a value (full or config)".to_string())?;
                mode = Some(match v.trim().to_ascii_lowercase().as_str() {
                    "full" | "data" => Mode::Full,
                    "config" | "config-only" | "config_only" | "meta" => Mode::Config,
                    other => {
                        return Err(format!(
                            "invalid --mode '{}': expected full or config",
                            other
                        ))
                    }
                });
            }
            "--kind" => {
                let v = it
                    .next()
                    .ok_or_else(|| "--kind requires a value".to_string())?;
                kind_arg = Some(v);
            }
            "--config" | "--config-only" => mode = Some(Mode::Config),
            "--full" => mode = Some(Mode::Full),
            "--strict-memory" => strict_memory = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown option '{}' (try --help)", other));
            }
            other => {
                if path.is_some() {
                    return Err(format!("unexpected extra argument '{}'", other));
                }
                path = Some(PathBuf::from(other));
            }
        }
    }
    let path = path.ok_or_else(|| "missing <path> (try --help)".to_string())?;
    let kind = match kind_arg.as_deref() {
        None => None,
        Some(v) if v.eq_ignore_ascii_case("auto") => None,
        Some(v) => Some(parse_kind(v)?),
    };
    Ok(Some(Args {
        path,
        mode,
        kind,
        strict_memory,
    }))
}

fn detect_kind(path: &Path) -> Result<Kind, String> {
    if is_cf_file(path) {
        return Ok(Kind::Cf);
    }
    if is_dt_file(path) {
        return Ok(Kind::Dt);
    }
    let is_1cd = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("1cd"))
        .unwrap_or(false)
        || path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case("1Cv8.1CD"))
            .unwrap_or(false);
    if is_1cd {
        return Ok(Kind::OneCd);
    }
    Err(format!(
        "cannot determine source kind of '{}': expected 1Cv8.1CD, .dt or .cf (use --kind)",
        path.display()
    ))
}

fn main() {
    let args = match parse_args() {
        Ok(Some(a)) => a,
        Ok(None) => return,
        Err(e) => {
            eprintln!("mem_info: {}", e);
            eprintln!("{}", USAGE);
            std::process::exit(2);
        }
    };

    // Resolve directory -> 1Cv8.1CD, and load storage settings once.
    let resolved = match resolve_base_source(&args.path) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mem_info: {}", e);
            std::process::exit(1);
        }
    };
    init_storage_settings();
    let kind = match args.kind {
        Some(k) => k,
        None => match detect_kind(&resolved) {
            Ok(k) => k,
            Err(e) => {
                eprintln!("mem_info: {}", e);
                std::process::exit(1);
            }
        },
    };
    let mode = args.mode.unwrap_or(match kind {
        Kind::Cf => Mode::Config,
        Kind::Dt | Kind::OneCd => Mode::Full,
    });

    let (rss_before, peak_before) = memory_counters();
    println!(
        "mem_info: path={} kind={} mode={}",
        resolved.display(),
        kind.as_str(),
        match mode {
            Mode::Full => "full",
            Mode::Config => "config",
        }
    );
    println!(
        "before: rss={}MB peak={}MB",
        mb_string(rss_before),
        mb_string(peak_before)
    );
    let settings = storage_settings();
    let budget = cache_budget();
    println!("storage: {}", settings.summary());
    println!(
        "budget: mode={} page_cache_budget={:.1}MB raw_cache_budget={:.1}MB disk_cache_budget={}",
        budget.mode.as_str(),
        budget.page_cache_bytes as f64 / MIB as f64,
        budget.raw_cache_bytes as f64 / MIB as f64,
        if budget.cache_max_bytes == 0 {
            "unlimited".to_string()
        } else {
            format!("{:.1}MB", budget.cache_max_bytes as f64 / MIB as f64)
        }
    );
    let pre_status = memory_status();
    match pre_status.pressure {
        MemoryPressure::Ok => println!("memory: {}", pre_status.summary()),
        MemoryPressure::SoftLimit => {
            println!("memory: warning: soft limit reached before load ({})", pre_status.summary())
        }
        MemoryPressure::HardLimit => {
            println!("memory: warning: hard limit exceeded before load ({})", pre_status.summary())
        }
    }

    let timer = PhaseTimer::new(format!("mem_info.load.{}.{}", kind.as_str(), match mode {
        Mode::Full => "full",
        Mode::Config => "config",
    }));
    let started_instant = std::time::Instant::now();
    let result: Result<Session, String> = match (kind, mode) {
        (Kind::OneCd, Mode::Full) => Session::open_base(&resolved),
        (Kind::OneCd, Mode::Config) => Session::open_base_config(&resolved),
        (Kind::Dt, Mode::Full) => Session::open_dt(&resolved),
        (Kind::Dt, Mode::Config) => Session::open_dt_config(&resolved),
        (Kind::Cf, _) => {
            if mode == Mode::Full {
                eprintln!(
                    "mem_info: note: .cf has no infobase rows; loading configuration metadata only"
                );
            }
            Session::open_cf(&resolved)
        }
    };
    let elapsed_ms = started_instant.elapsed().as_secs_f64() * 1000.0;
    let _ = timer.finish();
    let (rss_after, peak_after) = memory_counters();

    match result {
        Ok(session) => {
            let config = &session.db.config;
            let objects = config.objects.len();
            let catalog_items: usize = session.db.catalogs.values().map(Vec::len).sum();
            let documents: usize = session.db.documents.values().map(Vec::len).sum();
            let info_records: usize = session
                .db
                .information_registers
                .values()
                .map(Vec::len)
                .sum();
            println!("elapsed: {:.1}ms ({:.3}s)", elapsed_ms, elapsed_ms / 1000.0);
            println!(
                "after: rss={}MB peak={}MB delta_rss={}MB",
                mb_string(rss_after),
                mb_string(peak_after),
                mb_delta_string(rss_after as i64 - rss_before as i64)
            );
            println!(
                "loaded: objects={} catalog_items={} documents={} information_records={}",
                objects, catalog_items, documents, info_records
            );
            let settings = storage_settings();
            let status = memory_status();
            let budget = cache_budget();
            println!("memory: {}", status.summary());
            println!("storage: {}", settings.summary());
            let cache_max_text = if budget.cache_max_bytes == 0 {
                "unlimited".to_string()
            } else {
                format!("{:.1}MB", budget.cache_max_bytes as f64 / MIB as f64)
            };
            println!(
                "effective: mode={} page_cache={:.1}MB raw_cache={:.1}MB cache_max={} cache_root={} forms_cache={} compression={} configured_page_cache={:.1}MB configured_raw_cache={:.1}MB configured_cache_max={}",
                budget.mode.as_str(),
                budget.page_cache_bytes as f64 / MIB as f64,
                budget.raw_cache_bytes as f64 / MIB as f64,
                cache_max_text,
                settings.cache_dir_for(&resolved).display(),
                settings.forms_cache,
                settings.cache_compression,
                status.page_cache_bytes as f64 / MIB as f64,
                status.raw_cache_bytes as f64 / MIB as f64,
                if settings.effective_cache_max_bytes() == 0 {
                    "unlimited".to_string()
                } else {
                    format!("{:.1}MB", settings.effective_cache_max_bytes() as f64 / MIB as f64)
                }
            );
            let mut hard_exceeded = false;
            match status.pressure {
                MemoryPressure::Ok => println!("memory_check: ok ({})", status.summary()),
                MemoryPressure::SoftLimit => println!(
                    "memory_check: warning: soft memory limit reached; caches shrink/prune on demand ({})",
                    status.summary()
                ),
                MemoryPressure::HardLimit => {
                    println!("memory_check: hard limit exceeded: {}", status.summary());
                    hard_exceeded = true;
                }
            }
            if hard_exceeded && args.strict_memory {
                eprintln!(
                    "mem_info: error: memory hard limit exceeded (--strict-memory): RSS {:.1}MB >= hard limit {}MB",
                    status.current_rss_bytes as f64 / MIB as f64,
                    settings.memory_hard_limit_mb
                );
                std::process::exit(3);
            }
        }
        Err(e) => {
            let (rss_now, peak_now) = memory_counters();
            println!("elapsed: {:.1}ms ({:.3}s)", elapsed_ms, elapsed_ms / 1000.0);
            println!(
                "after_failure: rss={}MB peak={}MB",
                mb_string(rss_now),
                mb_string(peak_now.max(peak_after))
            );
            eprintln!("mem_info: error: {}", e);
            std::process::exit(1);
        }
    }
}
