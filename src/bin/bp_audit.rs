//! Audit real 1C configuration modules (`.dt`) against the BSL parser.
//!
//! Usage:
//!   bp_audit <path.dt> [--fail-dir <dir>] [--limit N]
//!   bp_audit --fail-dir <dir> ...   (path may come from REMOVE1C_DT)
//!
//! The tool loads the configuration metadata (via `load_dt_plans`), collects
//! every object and form module, parses them with `lang::parse_module`, prints
//! error statistics and call-frequency tables. Module texts with parse errors
//! are written only to the explicitly requested temporary directory.

use remove_1c::core::Db;
use remove_1c::lang::{
    ast::{Expr, LValue, Module, Stmt},
    parse_module, run_module_with_db,
};
use remove_1c::meta::loader::{load_configuration_from_cf, load_dt_plans};
use remove_1c::meta::ObjectKind;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModuleKind {
    Object,
    Form,
    Common,
}

impl ModuleKind {
    fn as_str(self) -> &'static str {
        match self {
            ModuleKind::Object => "object",
            ModuleKind::Form => "form",
            ModuleKind::Common => "common",
        }
    }
}

fn kind_name(kind: &ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Catalog => "Catalog",
        ObjectKind::Document => "Document",
        ObjectKind::DocumentJournal => "DocumentJournal",
        ObjectKind::BusinessProcess => "BusinessProcess",
        ObjectKind::Task => "Task",
        ObjectKind::Enumeration => "Enumeration",
        ObjectKind::AccumulationRegister => "AccumulationRegister",
        ObjectKind::InformationRegister => "InformationRegister",
        ObjectKind::Report => "Report",
        ObjectKind::DataProcessor => "DataProcessor",
        ObjectKind::Constant => "Constant",
        ObjectKind::ChartOfAccounts => "ChartOfAccounts",
        ObjectKind::ChartOfCharacteristicTypes => "ChartOfCharacteristicTypes",
        ObjectKind::ChartOfCalculationTypes => "ChartOfCalculationTypes",
        ObjectKind::AccountingRegister => "AccountingRegister",
        ObjectKind::CalculationRegister => "CalculationRegister",
        ObjectKind::ExchangePlan => "ExchangePlan",
        ObjectKind::FilterCriterion => "FilterCriterion",
        ObjectKind::Sequence => "Sequence",
        ObjectKind::ExternalDataSource => "ExternalDataSource",
    }
}

struct ModuleEntry {
    kind: ModuleKind,
    owner: String,
    source: String,
}

fn normalize_error(msg: &str) -> String {
    // Strip a leading `line N:` or `N:C:` position.
    let mut s = msg.trim().to_string();
    if let Some(rest) = s.strip_prefix("line ") {
        if let Some(idx) = rest.find(':') {
            let head = &rest[..idx];
            if head.chars().all(|c| c.is_ascii_digit()) {
                s = rest[idx + 1..].trim_start().to_string();
            }
        }
    } else {
        let parts: Vec<&str> = s.splitn(3, ':').collect();
        if parts.len() == 3
            && !parts[0].is_empty()
            && !parts[1].is_empty()
            && parts[0].chars().all(|ch| ch.is_ascii_digit())
            && parts[1].chars().all(|ch| ch.is_ascii_digit())
        {
            s = parts[2].trim_start().to_string();
        }
    }
    // Normalize variable parts of messages emitted by the parser/lexer.
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    let mut word = String::new();
    let flush_word = |w: &mut String, out: &mut String, next: &mut std::iter::Peekable<std::str::Chars>| {
        let lower = w.to_lowercase();
        match lower.as_str() {
            "identifier" => {
                // Skip the following whitespace + identifier spelling.
                out.push_str("identifier");
                while next.peek().map(|c| c.is_whitespace()).unwrap_or(false) {
                    next.next();
                }
                while next
                    .peek()
                    .map(|c| c.is_alphanumeric() || *c == '_')
                    .unwrap_or(false)
                {
                    next.next();
                }
            }
            "number" => {
                out.push_str("number");
                while next.peek().map(|c| c.is_whitespace()).unwrap_or(false) {
                    next.next();
                }
                while next
                    .peek()
                    .map(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
                    .unwrap_or(false)
                {
                    next.next();
                }
            }
            _ => out.push_str(w),
        }
        w.clear();
    };
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            if !word.is_empty() {
                flush_word(&mut word, &mut out, &mut chars);
            }
            if c == '"' {
                out.push('"');
                while let Some(ch) = chars.next() {
                    if ch == '"' {
                        break;
                    }
                }
                out.push('*');
                out.push('"');
            } else if c.is_ascii_digit() {
                while chars
                    .peek()
                    .map(|ch| ch.is_ascii_digit() || *ch == '.')
                    .unwrap_or(false)
                {
                    chars.next();
                }
                out.push('N');
            } else {
                out.push(c);
            }
        }
    }
    if !word.is_empty() {
        flush_word(&mut word, &mut out, &mut chars);
    }
    // Collapse whitespace.
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn line_of_error(msg: &str) -> Option<usize> {
    let s = msg.trim();
    if let Some(rest) = s.strip_prefix("line ") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return digits.parse().ok();
    }
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() {
        return digits.parse().ok();
    }
    None
}

fn snippet(source: &str, line: usize) -> String {
    if line == 0 {
        return String::new();
    }
    let text = source.lines().nth(line.saturating_sub(1)).unwrap_or("").trim();
    let mut s: String = text.chars().take(100).collect();
    if text.chars().count() > 100 {
        s.push_str("...");
    }
    s
}

fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[derive(Default)]
struct CallStats {
    globals: BTreeMap<String, usize>,
    methods: BTreeMap<String, usize>,
    news: BTreeMap<String, usize>,
    skip_local: bool,
    locals: std::collections::HashSet<String>,
}

impl CallStats {
    fn bump(map: &mut BTreeMap<String, usize>, name: &str) {
        *map.entry(name.to_lowercase()).or_insert(0) += 1;
    }

    fn visit_module(&mut self, module: &Module) {
        self.visit_stmts(&module.body);
        for f in &module.functions {
            self.visit_stmts(&f.body);
        }
    }

    /// Collects calls of `module`, optionally ignoring unqualified calls that
    /// resolve to a routine defined in the same module (to surface calls to
    /// platform/global functions).
    fn visit_module_filtered(&mut self, module: &Module, skip_local: bool) {
        self.skip_local = skip_local;
        self.locals = if skip_local {
            module
                .functions
                .iter()
                .map(|f| f.name.to_lowercase())
                .collect()
        } else {
            Default::default()
        };
        self.visit_module(module);
    }

    fn visit_stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.visit_stmt(s);
        }
    }

    fn visit_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Located(_, inner) => self.visit_stmt(inner),
            Stmt::VarDecl(_) | Stmt::Break | Stmt::Continue => {}
            Stmt::Assign { target, value } => {
                self.visit_lvalue(target);
                self.visit_expr(value);
            }
            Stmt::ExprStmt(e) => self.visit_expr(e),
            Stmt::Raise(args) => {
                for e in args {
                    self.visit_expr(e);
                }
            }
            Stmt::Return(e) => {
                if let Some(e) = e {
                    self.visit_expr(e);
                }
            }
            Stmt::If {
                branches,
                else_branch,
            } => {
                for (c, b) in branches {
                    self.visit_expr(c);
                    self.visit_stmts(b);
                }
                self.visit_stmts(else_branch);
            }
            Stmt::While { cond, body } => {
                self.visit_expr(cond);
                self.visit_stmts(body);
            }
            Stmt::ForEach { iter, body, .. } => {
                self.visit_expr(iter);
                self.visit_stmts(body);
            }
            Stmt::ForRange {
                start, end, body, ..
            } => {
                self.visit_expr(start);
                self.visit_expr(end);
                self.visit_stmts(body);
            }
            Stmt::Try { body, handler } => {
                self.visit_stmts(body);
                self.visit_stmts(handler);
            }
        }
    }

    fn visit_lvalue(&mut self, lv: &LValue) {
        match lv {
            LValue::Var(_) => {}
            LValue::Field { target, .. } => self.visit_expr(target),
            LValue::Index { target, index } => {
                self.visit_expr(target);
                self.visit_expr(index);
            }
        }
    }

    fn visit_expr(&mut self, e: &Expr) {
        match e {
            Expr::Number(_)
            | Expr::Str(_)
            | Expr::DateLit(_)
            | Expr::Bool(_)
            | Expr::Undefined
            | Expr::Null
            | Expr::Var(_) => {}
            Expr::Unary { expr, .. } | Expr::Await(expr) => self.visit_expr(expr),
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                self.visit_expr(cond);
                self.visit_expr(then_expr);
                self.visit_expr(else_expr);
            }
            Expr::Binary { left, right, .. } => {
                self.visit_expr(left);
                self.visit_expr(right);
            }
            Expr::Call { name, args } => {
                if !self.skip_local || !self.locals.contains(&name.to_lowercase()) {
                    Self::bump(&mut self.globals, name);
                }
                for a in args {
                    self.visit_expr(a);
                }
            }
            Expr::Field { target, .. } => self.visit_expr(target),
            Expr::Method { target, name, args } => {
                Self::bump(&mut self.methods, name);
                self.visit_expr(target);
                for a in args {
                    self.visit_expr(a);
                }
            }
            Expr::Index { target, index } => {
                self.visit_expr(target);
                self.visit_expr(index);
            }
            Expr::New { type_name, args } => {
                Self::bump(&mut self.news, type_name);
                for a in args {
                    self.visit_expr(a);
                }
            }
        }
    }
}

fn top(map: &BTreeMap<String, usize>, limit: usize) -> Vec<(String, usize)> {
    let mut v: Vec<(String, usize)> = map.iter().map(|(k, n)| (k.clone(), *n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(limit);
    v
}

fn stmt_weight(stmt: &Stmt) -> usize {
    match stmt {
        Stmt::Located(_, inner) => stmt_weight(inner),
        Stmt::VarDecl(_) | Stmt::Break | Stmt::Continue | Stmt::Raise(_) => 1,
        Stmt::Assign { .. } | Stmt::ExprStmt(_) | Stmt::Return(_) => 1,
        Stmt::If {
            branches,
            else_branch,
        } => {
            1 + branches
                .iter()
                .map(|(_, body)| body.iter().map(stmt_weight).sum::<usize>())
                .sum::<usize>()
                + else_branch.iter().map(stmt_weight).sum::<usize>()
        }
        Stmt::While { body, .. } | Stmt::ForEach { body, .. } | Stmt::ForRange { body, .. } => {
            1 + body.iter().map(stmt_weight).sum::<usize>()
        }
        Stmt::Try { body, handler } => {
            1 + body.iter().map(stmt_weight).sum::<usize>()
                + handler.iter().map(stmt_weight).sum::<usize>()
        }
    }
}

fn collection_for_kind(kind: &ObjectKind) -> Option<&'static str> {
    Some(match kind {
        ObjectKind::Catalog => "Справочники",
        ObjectKind::Document => "Документы",
        ObjectKind::InformationRegister => "РегистрыСведений",
        ObjectKind::AccumulationRegister => "РегистрыНакопления",
        ObjectKind::AccountingRegister => "РегистрыБухгалтерии",
        ObjectKind::CalculationRegister => "РегистрыРасчета",
        ObjectKind::Report => "Отчеты",
        ObjectKind::DataProcessor => "Обработки",
        ObjectKind::ChartOfAccounts => "ПланыСчетов",
        ObjectKind::ChartOfCharacteristicTypes => "ПланыВидовХарактеристик",
        ObjectKind::ChartOfCalculationTypes => "ПланыВидовРасчета",
        ObjectKind::ExchangePlan => "ПланыОбмена",
        ObjectKind::Constant => "Константы",
        ObjectKind::Enumeration => "Перечисления",
        ObjectKind::DocumentJournal => "ЖурналыДокументов",
        ObjectKind::BusinessProcess => "БизнесПроцессы",
        ObjectKind::Task => "Задачи",
        ObjectKind::FilterCriterion => "КритерииОтбора",
        ObjectKind::Sequence => "Последовательности",
        ObjectKind::ExternalDataSource => "ВнешниеИсточникиДанных",
    })
}

fn run_smoke(config: &remove_1c::meta::Configuration, limit: usize, min_weight: usize) {
    // Pick the simplest exported parameterless routines of common modules and
    // object manager modules (called through `Коллекция.Объект.Метод()`).
    let mut candidates: Vec<(usize, String, String, bool)> = Vec::new();
    for module in &config.common_modules {
        if module.module.trim().is_empty() {
            continue;
        }
        let Ok(ast) = parse_module(&module.module) else {
            continue;
        };
        for f in &ast.functions {
            if !f.exported || !f.params.is_empty() {
                continue;
            }
            let weight: usize = f.body.iter().map(stmt_weight).sum();
            if weight < min_weight {
                continue;
            }
            candidates.push((
                weight,
                format!("{}.{}", module.name, f.name),
                format!("{}.{}();", module.name, f.name),
                false,
            ));
        }
    }
    for obj in &config.objects {
        let source = config.manager_module(&obj.name);
        if source.trim().is_empty() {
            continue;
        }
        let Some(collection) = collection_for_kind(&obj.kind) else {
            continue;
        };
        let Ok(ast) = parse_module(source) else {
            continue;
        };
        for f in &ast.functions {
            if !f.exported || !f.params.is_empty() {
                continue;
            }
            let weight: usize = f.body.iter().map(stmt_weight).sum();
            if weight < min_weight {
                continue;
            }
            candidates.push((
                weight,
                format!("manager:{}.{}.{}", collection, obj.name, f.name),
                format!("{}.{}.{}();", collection, obj.name, f.name),
                true,
            ));
        }
    }
    candidates.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let total_candidates = candidates.len();
    let total_manager = candidates.iter().filter(|c| c.3).count();
    let total_common = total_candidates - total_manager;
    candidates.truncate(limit);
    let picked_manager = candidates.iter().filter(|c| c.3).count();
    let picked_common = candidates.len() - picked_manager;
    let db = Db::new(config.clone());
    let mut passed = 0usize;
    let mut passed_common = 0usize;
    let mut passed_manager = 0usize;
    let mut failures: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    println!(
        "\n=== smoke: running {} simplest exported parameterless routines ({} common, {} manager; of {} candidates: {} common, {} manager) ===",
        candidates.len(),
        picked_common,
        picked_manager,
        total_candidates,
        total_common,
        total_manager
    );
    let trace = std::env::var("BP_AUDIT_SMOKE_TRACE").ok().as_deref() == Some("1");
    for (weight, label, call, is_manager) in &candidates {
        if trace {
            eprintln!("[smoke] running {} :: {}", label, call);
        }
        match run_module_with_db(&db, call) {
            Ok(_) => {
                passed += 1;
                if *is_manager {
                    passed_manager += 1;
                } else {
                    passed_common += 1;
                }
                println!("  ok   {} (weight {})", label, weight);
            }
            Err(err) => {
                let text = err.to_string();
                let normalized = normalize_error(&text).chars().take(160).collect::<String>();
                failures
                    .entry(normalized)
                    .or_default()
                    .push((label.clone(), String::new()));
                println!("  FAIL {}: {}", label, text);
            }
        }
    }
    println!(
        "\n=== smoke summary: {}/{} passed ({:.1}%) | common {}/{} | manager {}/{} ===",
        passed,
        candidates.len(),
        if candidates.is_empty() {
            100.0
        } else {
            passed as f64 * 100.0 / candidates.len() as f64
        },
        passed_common,
        picked_common,
        passed_manager,
        picked_manager
    );
    let mut groups: Vec<(String, Vec<(String, String)>)> = failures.into_iter().collect();
    groups.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    println!("\n=== smoke failure groups ===");
    for (rank, (reason, items)) in groups.iter().enumerate().take(40) {
        println!("[{:>2}] count={:<3} :: {}", rank + 1, items.len(), reason);
        for (label, extra) in items.iter().take(3) {
            if extra.is_empty() {
                println!("      e.g. {}", label);
            } else {
                println!("      e.g. {} {}", label, extra);
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut dt_path: Option<String> = None;
    let mut fail_dir: Option<PathBuf> = None;
    let mut limit: Option<usize> = None;
    let mut common_only = false;
    let mut parse_file: Option<PathBuf> = None;
    let mut smoke: Option<usize> = None;
    let mut smoke_min_weight = 0usize;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--fail-dir" => {
                i += 1;
                if i < args.len() {
                    fail_dir = Some(PathBuf::from(&args[i]));
                }
            }
            "--limit" => {
                i += 1;
                if i < args.len() {
                    limit = args[i].parse().ok();
                }
            }
            "--common-only" => {
                common_only = true;
            }
            "--parse-file" => {
                i += 1;
                if i < args.len() {
                    parse_file = Some(PathBuf::from(&args[i]));
                }
            }
            "--smoke" => {
                if i + 1 < args.len() {
                    if let Ok(n) = args[i + 1].parse::<usize>() {
                        smoke = Some(n);
                        i += 1;
                        i += 1;
                        continue;
                    }
                }
                smoke = Some(40);
            }
            "--smoke-min-weight" => {
                i += 1;
                if i < args.len() {
                    smoke_min_weight = args[i].parse().unwrap_or(0);
                }
            }
            other if other.starts_with("--") => {
                eprintln!("unknown option: {}", other);
                std::process::exit(2);
            }
            other => {
                if dt_path.is_none() {
                    dt_path = Some(other.to_string());
                }
            }
        }
        i += 1;
    }
    if let Some(path) = parse_file {
        let source = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("cannot read {}: {}", path.display(), e);
                std::process::exit(1);
            }
        };
        match parse_module(&source) {
            Ok(ast) => {
                println!(
                    "parsed ok: {} functions, {} module vars, {} top-level statements",
                    ast.functions.len(),
                    ast.vars.len(),
                    ast.body.len()
                );
                return;
            }
            Err(e) => {
                eprintln!("parse failed: {}", e);
                std::process::exit(1);
            }
        }
    }
    let dt_path = match dt_path.or_else(|| std::env::var("REMOVE1C_DT").ok()) {
        Some(p) if !p.trim().is_empty() => p,
        _ => {
            eprintln!(
                "usage: bp_audit <path.dt|path.cf> [--common-only] [--fail-dir <dir>] [--limit N] [--smoke [N]]"
            );
            eprintln!("       (path may also be set via REMOVE1C_DT)");
            std::process::exit(2);
        }
    };
    let started = std::time::Instant::now();
    let is_cf = Path::new(&dt_path)
        .extension()
        .map(|e| e.eq_ignore_ascii_case("cf"))
        .unwrap_or(false);
    let config = if is_cf {
        match load_configuration_from_cf(Path::new(&dt_path)) {
            Ok(config) => config,
            Err(e) => {
                eprintln!("load_configuration_from_cf failed: {}", e);
                std::process::exit(1);
            }
        }
    } else {
        let file = match File::open(&dt_path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("error opening {}: {}", dt_path, e);
                std::process::exit(1);
            }
        };
        match load_dt_plans(&mut BufReader::new(file)) {
            Ok(p) => p.config,
            Err(e) => {
                eprintln!("load_dt_plans failed: {}", e);
                std::process::exit(1);
            }
        }
    };
    let config = &config;
    let mut coverage: BTreeMap<&'static str, (usize, usize, usize)> = BTreeMap::new();
    for obj in &config.objects {
        let key = kind_name(&obj.kind);
        let entry = coverage.entry(key).or_insert((0, 0, 0));
        entry.2 += 1;
        if !config.manager_module(&obj.name).trim().is_empty() {
            entry.0 += 1;
        }
        if !config.record_set_module(&obj.name).trim().is_empty() {
            entry.1 += 1;
        }
    }
    let mgr_total = coverage.values().map(|v| v.0).sum::<usize>();
    let rec_total = coverage.values().map(|v| v.1).sum::<usize>();
    eprintln!(
        "loaded configuration '{}' ({} objects, {} common modules, {} manager modules, {} record set modules) in {:.1}s",
        config.name,
        config.objects.len(),
        config.common_modules.len(),
        mgr_total,
        rec_total,
        started.elapsed().as_secs_f64()
    );
    for (kind, (mgr, rec, total)) in &coverage {
        if *mgr > 0 || *rec > 0 {
            eprintln!(
                "  modules {:>20}: manager {}/{} record_set {}/{}",
                kind, mgr, total, rec, total
            );
        }
    }

    if let Some(limit) = smoke {
        // Real configuration call chains (subsystems, common modules, manager
        // modules) can recurse deeply; run smoke in a thread with a large stack
        // so the interpreter never overflows the default main-thread stack.
        let cfg = config.clone();
        let worker = std::thread::Builder::new()
            .name("bp-audit-smoke".into())
            .stack_size(64 * 1024 * 1024)
            .spawn(move || run_smoke(&cfg, limit, smoke_min_weight))
            .expect("spawn smoke thread");
        if let Err(e) = worker.join() {
            eprintln!("smoke thread failed: {:?}", e);
        }
        return;
    }

    let common_total = config.common_modules.len();
    let common_with_source = config
        .common_modules
        .iter()
        .filter(|m| !m.module.trim().is_empty())
        .count();
    let common_source_bytes: usize = config
        .common_modules
        .iter()
        .map(|m| m.module.len())
        .sum();

    // Collect modules, skipping empty sources and duplicate form.module vs
    // layout.module copies.
    let mut modules: Vec<ModuleEntry> = Vec::new();
    if !common_only {
        for obj in &config.objects {
            if !obj.module.trim().is_empty() {
                modules.push(ModuleEntry {
                    kind: ModuleKind::Object,
                    owner: format!("Object:{}:{}", kind_name(&obj.kind), obj.name),
                    source: obj.module.clone(),
                });
            }
            for form in &obj.forms {
                let form_mod = if form.module.trim().is_empty() {
                    ""
                } else {
                    form.module.as_str()
                };
                let layout_mod = match &form.layout {
                    Some(l) if !l.module.trim().is_empty() => l.module.as_str(),
                    _ => "",
                };
                let owner = format!(
                    "Form:{}:{}:{}",
                    kind_name(&obj.kind),
                    obj.name,
                    form.name
                );
                if !form_mod.is_empty() {
                    modules.push(ModuleEntry {
                        kind: ModuleKind::Form,
                        owner: format!("{} [module]", owner),
                        source: form_mod.to_string(),
                    });
                    if !layout_mod.is_empty() && layout_mod != form_mod {
                        modules.push(ModuleEntry {
                            kind: ModuleKind::Form,
                            owner: format!("{} [layout-extra]", owner),
                            source: layout_mod.to_string(),
                        });
                    }
                } else if !layout_mod.is_empty() {
                    modules.push(ModuleEntry {
                        kind: ModuleKind::Form,
                        owner: format!("{} [layout]", owner),
                        source: layout_mod.to_string(),
                    });
                }
            }
        }
    }
    for module in &config.common_modules {
        if !module.module.trim().is_empty() {
            modules.push(ModuleEntry {
                kind: ModuleKind::Common,
                owner: format!("CommonModule:{}", module.name),
                source: module.module.clone(),
            });
        }
    }
    let modules = if let Some(limit) = limit {
        modules.into_iter().take(limit).collect::<Vec<_>>()
    } else {
        modules
    };

    if let Some(dir) = &fail_dir {
        if let Err(e) = std::fs::create_dir_all(dir) {
            eprintln!("warning: cannot create fail dir {}: {}", dir.display(), e);
            fail_dir = None;
        }
    }

    let mut object_total = 0usize;
    let mut form_total = 0usize;
    let mut object_ok = 0usize;
    let mut form_ok = 0usize;
    let mut common_ok = 0usize;
    let mut error_groups: BTreeMap<String, Vec<(String, String, usize, String)>> = BTreeMap::new();
    let mut total_bytes = 0usize;
    let mut total_lines = 0usize;
    let mut stats = CallStats::default();
    let mut common_stats = CallStats::default();

    for (idx, m) in modules.iter().enumerate() {
        match m.kind {
            ModuleKind::Object => object_total += 1,
            ModuleKind::Form => form_total += 1,
            ModuleKind::Common => {}
        }
        total_bytes += m.source.len();
        total_lines += m.source.lines().count();
        match parse_module(&m.source) {
            Ok(ast) => {
                match m.kind {
                    ModuleKind::Object => {
                        object_ok += 1;
                        stats.visit_module(&ast);
                    }
                    ModuleKind::Form => {
                        form_ok += 1;
                        stats.visit_module(&ast);
                    }
                    ModuleKind::Common => {
                        common_ok += 1;
                        common_stats.visit_module_filtered(&ast, true);
                    }
                }
            }
            Err(msg) => {
                let line = line_of_error(&msg).unwrap_or(0);
                let group = normalize_error(&msg);
                let frag = snippet(&m.source, line);
                error_groups.entry(group).or_default().push((
                    m.owner.clone(),
                    msg.clone(),
                    line,
                    frag,
                ));
                if let Some(dir) = &fail_dir {
                    let fname = format!(
                        "{:04}_{}_{}.bsl",
                        idx,
                        m.kind.as_str(),
                        sanitize_name(&m.owner)
                    );
                    let _ = std::fs::write(
                        dir.join(fname),
                        format!("// owner: {}\n// error: {}\n{}", m.owner, msg, m.source),
                    );
                }
                if error_groups.len() > 5000 {
                    // keep memory bounded on huge dumps
                }
            }
        }
    }

    let object_fail = object_total - object_ok;
    let form_fail = form_total - form_ok;
    let total = object_total + form_total;
    let ok = object_ok + form_ok;
    let fail = object_fail + form_fail;
    let pct = |a: usize, b: usize| -> f64 {
        if b == 0 {
            100.0
        } else {
            a as f64 * 100.0 / b as f64
        }
    };

    println!("=== bp_audit summary ===");
    println!(
        "modules_total={} modules_parsed={} modules_failed={} parse_rate={:.2}%",
        total,
        ok,
        fail,
        pct(ok, total)
    );
    println!(
        "objects: total={} parsed={} failed={} parse_rate={:.2}%",
        object_total,
        object_ok,
        object_fail,
        pct(object_ok, object_total)
    );
    println!(
        "forms: total={} parsed={} failed={} parse_rate={:.2}%",
        form_total,
        form_ok,
        form_fail,
        pct(form_ok, form_total)
    );
    println!(
        "source: {} bytes, {} lines, error_groups={}",
        total_bytes,
        total_lines,
        error_groups.len()
    );
    println!(
        "common_modules: total={} with_source={} parsed={} failed={} parse_rate={:.2}% source_bytes={} source_lines={}",
        common_total,
        common_with_source,
        common_ok,
        common_with_source.saturating_sub(common_ok),
        pct(common_ok, common_with_source),
        common_source_bytes,
        config
            .common_modules
            .iter()
            .map(|m| m.module.lines().count())
            .sum::<usize>()
    );

    let mut groups: Vec<(String, Vec<(String, String, usize, String)>)> =
        error_groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

    println!("\n=== top parse error groups ===");
    for (rank, (group, examples)) in groups.iter().take(40).enumerate() {
        println!("[{:>2}] count={:<5} :: {}", rank + 1, examples.len(), group);
        for (owner, msg, line, frag) in examples.iter().take(3) {
            println!(
                "      e.g. {} line={} msg={} | {}",
                owner, line, msg, frag
            );
        }
    }

    println!("\n=== top global calls (100) ===");
    for (name, count) in top(&stats.globals, 100) {
        println!("{:>7}  {}", count, name);
    }
    println!("\n=== top method calls (100) ===");
    for (name, count) in top(&stats.methods, 100) {
        println!("{:>7}  .{}", count, name);
    }
    println!("\n=== constructors (Новый<Тип>, all) ===");
    for (name, count) in top(&stats.news, usize::MAX) {
        println!("{:>7}  {}", count, name);
    }
    println!("\n=== common module global calls (150) ===");
    for (name, count) in top(&common_stats.globals, 150) {
        println!("{:>7}  {}", count, name);
    }
    println!("\n=== common module method calls (150) ===");
    for (name, count) in top(&common_stats.methods, 150) {
        println!("{:>7}  .{}", count, name);
    }
    println!("\n=== common module constructors (all) ===");
    for (name, count) in top(&common_stats.news, usize::MAX) {
        println!("{:>7}  {}", count, name);
    }
}
