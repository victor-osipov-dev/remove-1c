//! `forms_probe` — canonical read-only probe of managed forms on real
//! configurations (`.cf`, `.dt`, `1Cv8.1CD` / InfoBaseClone directories).
//!
//! Loads the configuration read-only (the same `Session` / loader path as the
//! GUI, including the warm form-layout cache), enumerates configured managed
//! forms deterministically `(kind, object, form)`, opens each form through
//! `ObjectForm::open` and executes the first executable command of each
//! opened form (bounded by `--cmd-max` total command runs). Errors are
//! categorized into normalized buckets (numbers and quoted arguments are
//! replaced) so different waves can compare the same top categories.
//!
//! Usage:
//!   forms_probe --config <path|UAT|ZUP|UPP|InfoBaseClone> [options]
//!
//! Options:
//!   --offset N          skip the first N selected forms (default 0)
//!   --limit N           probe at most N forms (default: all)
//!   --cmd-max N         total command-execution budget (default: unlimited,
//!                       i.e. first command of every opened form)
//!   --kind <K>[,<K>...] filter by object kind: Report, DataProcessor,
//!                       Catalog, Document, ... (names are case-insensitive)
//!   --filter <substr>   form / object / full-name substring (case-insensitive)
//!   --only-name <substr> narrow to one form: exact kind.object.form,
//!                       object.form or form name, else first substring match
//!   --trace             print detailed per-form result (form, kind, object,
//!                       errors, command, messages)
//!   --top N             number of top error categories to print (default 15)
//!   --json              print the full machine-readable JSON result
//!   --out <file>        write the full JSON result (all forms) to <file>
//!   --canary            probe the curated canary set (~30-50 forms covering
//!                       the top error categories; missing forms are skipped
//!                       with a note)
//!   --help              print this help
//!
//! Exit code: 0 when the probe ran (even if forms errored), 2 on usage /
//! configuration path error, 1 on load / output error.
//!
//! Environment:
//!   REMOVE1C_REAL_CONFIG_DIR   directory searched for UAT/ZUP/UPP aliases
//!                              (default `C:\Users\victor\Desktop\Projects\1c\configs`)

use remove_1c::api::Session;
use remove_1c::forms::object_form::ObjectForm;
use remove_1c::meta::{Configuration, ObjectKind};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

const DEFAULT_CONFIG_DIR: &str = r"C:\Users\victor\Desktop\Projects\1c\configs";
const CONFIG_DIR_ENV: &str = "REMOVE1C_REAL_CONFIG_DIR";
const DEFAULT_INFO_BASE_CLONE: &str = r"C:\Users\victor\Documents\InfoBaseClone";
const MAX_CATEGORY_CHARS: usize = 160;
const MAX_MESSAGES_PER_FORM: usize = 8;
const MAX_MESSAGE_CHARS: usize = 300;

const ALL_KINDS: &[&str] = &[
    "Catalog",
    "Document",
    "DocumentJournal",
    "BusinessProcess",
    "Task",
    "Enumeration",
    "AccumulationRegister",
    "InformationRegister",
    "Report",
    "DataProcessor",
    "Constant",
    "ChartOfAccounts",
    "ChartOfCharacteristicTypes",
    "ChartOfCalculationTypes",
    "AccountingRegister",
    "CalculationRegister",
    "ExchangePlan",
    "FilterCriterion",
    "Sequence",
    "ExternalDataSource",
];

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

fn parse_kind(raw: &str) -> Option<&'static str> {
    let needle = raw.trim();
    ALL_KINDS
        .iter()
        .copied()
        .find(|k| k.eq_ignore_ascii_case(needle))
}

// ---------------------------------------------------------------------------
// CLI arguments
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct Args {
    config: Option<String>,
    offset: usize,
    limit: Option<usize>,
    cmd_max: usize,
    kinds: Vec<String>,
    filter: Option<String>,
    only_name: Option<String>,
    trace: bool,
    top: usize,
    json: bool,
    out: Option<String>,
    canary: bool,
    help: bool,
}

impl Default for Args {
    fn default() -> Self {
        Args {
            config: None,
            offset: 0,
            limit: None,
            cmd_max: usize::MAX,
            kinds: Vec::new(),
            filter: None,
            only_name: None,
            trace: false,
            top: 15,
            json: false,
            out: None,
            canary: false,
            help: false,
        }
    }
}

fn usage() -> &'static str {
    concat!(
        "usage: forms_probe --config <path|UAT|ZUP|UPP|InfoBaseClone> [options]\n",
        "  --offset N          skip first N selected forms (default 0)\n",
        "  --limit N           probe at most N forms (default all)\n",
        "  --cmd-max N         total command runs budget (default: one per opened form)\n",
        "  --kind K[,K...]     filter by object kind (Report, DataProcessor, Catalog, Document, ...)\n",
        "  --filter S          form/object/full-name substring filter (case-insensitive)\n",
        "  --only-name S       exact kind.object.form / object.form / form, else first substring\n",
        "  --trace             detailed per-form trace (form, kind, object, errors, command, messages)\n",
        "  --top N             top error categories to print (default 15)\n",
        "  --json              print full JSON result\n",
        "  --out FILE          write full JSON result to FILE\n",
        "  --canary            probe the curated canary set\n",
        "  --help              show this help\n",
        "\n",
        "Kinds: Catalog, Document, DocumentJournal, BusinessProcess, Task, Enumeration,\n",
        "  AccumulationRegister, InformationRegister, Report, DataProcessor, Constant,\n",
        "  ChartOfAccounts, ChartOfCharacteristicTypes, ChartOfCalculationTypes,\n",
        "  AccountingRegister, CalculationRegister, ExchangePlan, FilterCriterion,\n",
        "  Sequence, ExternalDataSource\n"
    )
}

fn parse_usize(flag: &str, value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("invalid value for {}: {:?} (expected a non-negative integer)", flag, value))
}

fn parse_args(raw: &[String]) -> Result<Args, String> {
    let mut args = Args::default();
    let mut index = 0usize;
    while index < raw.len() {
        let token = &raw[index];
        index += 1;
        if token.is_empty() {
            continue;
        }
        let (flag, inline_value) = match token.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (token.as_str(), None),
        };
        let mut take_value = |flag: &str| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            if index < raw.len() {
                let value = raw[index].clone();
                index += 1;
                return Ok(value);
            }
            Err(format!("missing value for {}", flag))
        };
        match flag {
            "--help" | "-h" => {
                if inline_value.is_some() {
                    return Err(format!("{} does not take a value", flag));
                }
                args.help = true;
            }
            "--config" => args.config = Some(take_value(flag)?),
            "--offset" => args.offset = parse_usize(flag, &take_value(flag)?)?,
            "--limit" => args.limit = Some(parse_usize(flag, &take_value(flag)?)?),
            "--cmd-max" => args.cmd_max = parse_usize(flag, &take_value(flag)?)?,
            "--top" => args.top = parse_usize(flag, &take_value(flag)?)?,
            "--kind" => {
                let value = take_value(flag)?;
                for part in value.split(',') {
                    let part = part.trim();
                    if part.is_empty() {
                        continue;
                    }
                    let canonical = parse_kind(part).ok_or_else(|| {
                        format!(
                            "unknown kind {:?} (known: {})",
                            part,
                            ALL_KINDS.join(", ")
                        )
                    })?;
                    if !args.kinds.iter().any(|k| k.eq_ignore_ascii_case(canonical)) {
                        args.kinds.push(canonical.to_string());
                    }
                }
                if args.kinds.is_empty() {
                    return Err("--kind requires at least one kind name".to_string());
                }
            }
            "--filter" => args.filter = Some(take_value(flag)?),
            "--only-name" => args.only_name = Some(take_value(flag)?),
            "--out" => args.out = Some(take_value(flag)?),
            "--trace" => {
                if inline_value.is_some() {
                    return Err("--trace does not take a value".to_string());
                }
                args.trace = true;
            }
            "--json" => {
                if inline_value.is_some() {
                    return Err("--json does not take a value".to_string());
                }
                args.json = true;
            }
            "--canary" => {
                if inline_value.is_some() {
                    return Err("--canary does not take a value".to_string());
                }
                args.canary = true;
            }
            other => return Err(format!("unknown argument: {}", other)),
        }
    }
    Ok(args)
}

// ---------------------------------------------------------------------------
// Configuration path / alias resolution
// ---------------------------------------------------------------------------

/// Returns the real file name for a configuration alias (`UAT`, `ZUP`, `UPP`),
/// or `None` when the input is not an alias.
fn alias_file_name(alias: &str) -> Option<&'static str> {
    match alias.trim().to_ascii_lowercase().as_str() {
        "uat" => Some("UATProf_2.2.31.1.cf"),
        "zup" => Some("HRM_3_1_40_24_cf.cf"),
        "upp" => Some("Enterprise_1_3_290_1_cf.cf"),
        _ => None,
    }
}

fn config_dir() -> PathBuf {
    std::env::var(CONFIG_DIR_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_DIR))
}

fn find_file_recursive(dir: &Path, file_name: &str, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if entry.file_name().to_string_lossy().eq_ignore_ascii_case(file_name) {
                return Some(path);
            }
        } else if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    for sub in dirs {
        if let Some(found) = find_file_recursive(&sub, file_name, depth - 1) {
            return Some(found);
        }
    }
    None
}

fn resolve_config_in(input: &str, config_dir: &Path) -> Result<PathBuf, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("empty configuration path".to_string());
    }
    let mut path: Option<PathBuf> = None;
    if input.eq_ignore_ascii_case("infobaseclone") {
        let candidate = PathBuf::from(DEFAULT_INFO_BASE_CLONE);
        if candidate.exists() {
            path = Some(candidate);
        } else {
            return Err(format!(
                "configuration alias InfoBaseClone: {} does not exist",
                candidate.display()
            ));
        }
    } else if let Some(file_name) = alias_file_name(input) {
        if !config_dir.is_dir() {
            return Err(format!(
                "configuration alias {}: config directory {} does not exist (set {})",
                input,
                config_dir.display(),
                CONFIG_DIR_ENV
            ));
        }
        // Prefer a file in the directory itself, then recurse deterministically.
        let direct = config_dir.join(file_name);
        let found = if direct.is_file() {
            Some(direct)
        } else {
            find_file_recursive(config_dir, file_name, 5)
        };
        let found = found.ok_or_else(|| {
            format!(
                "configuration alias {}: {} not found under {}",
                input,
                file_name,
                config_dir.display()
            )
        })?;
        path = Some(found);
    } else {
        let direct = PathBuf::from(input);
        if direct.exists() {
            path = Some(direct);
        } else if !input.contains(std::path::MAIN_SEPARATOR) && !input.contains('/') {
            let candidate = config_dir.join(input);
            if candidate.exists() {
                path = Some(candidate);
            }
        }
    }
    let path = path.ok_or_else(|| format!("configuration not found: {}", input))?;
    if path.is_dir() {
        let cd1 = path.join("1Cv8.1CD");
        if cd1.is_file() {
            return Ok(cd1);
        }
        return Err(format!(
            "configuration directory {} has no 1Cv8.1CD",
            path.display()
        ));
    }
    if !path.is_file() {
        return Err(format!("configuration is not a file: {}", path.display()));
    }
    Ok(path)
}

fn resolve_config(input: &str) -> Result<PathBuf, String> {
    resolve_config_in(input, &config_dir())
}

fn open_session(path: &Path) -> Result<Session, String> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "cf" => Session::open_cf(path),
        "dt" => Session::open_dt_config(path),
        _ => Session::open_base(path),
    }
}

// ---------------------------------------------------------------------------
// Form enumeration and selection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct FormRef {
    kind: String,
    object: String,
    form: String,
}

impl FormRef {
    fn full_name(&self) -> String {
        format!("{}.{}.{}", self.kind, self.object, self.form)
    }

    fn object_form(&self) -> String {
        format!("{}.{}", self.object, self.form)
    }
}

fn enumerate_forms(config: &Configuration) -> Vec<FormRef> {
    let mut forms = Vec::new();
    for obj in &config.objects {
        let kind = kind_name(&obj.kind).to_string();
        for form in &obj.forms {
            forms.push(FormRef {
                kind: kind.clone(),
                object: obj.name.clone(),
                form: form.name.clone(),
            });
        }
    }
    sort_forms(&mut forms);
    forms
}

/// Deterministic order: kind, object name, form name (ASCII case-insensitive
/// first, exact code-point order as tie-breaker).
fn sort_forms(forms: &mut [FormRef]) {
    forms.sort_by(|a, b| {
        a.kind
            .to_ascii_lowercase()
            .cmp(&b.kind.to_ascii_lowercase())
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.object.to_lowercase().cmp(&b.object.to_lowercase()))
            .then_with(|| a.object.cmp(&b.object))
            .then_with(|| a.form.to_lowercase().cmp(&b.form.to_lowercase()))
            .then_with(|| a.form.cmp(&b.form))
    });
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// Matches `--filter`: substring over object name, form name or full name.
fn matches_filter(form: &FormRef, filter: &str) -> bool {
    let filter = filter.trim();
    if filter.is_empty() {
        return true;
    }
    contains_ci(&form.object, filter)
        || contains_ci(&form.form, filter)
        || contains_ci(&form.full_name(), filter)
        || contains_ci(&form.object_form(), filter)
}

/// Matches `--kind` (`kind` strings are canonical, compared case-insensitively).
fn matches_kinds(form: &FormRef, kinds: &[String]) -> bool {
    kinds.is_empty() || kinds.iter().any(|k| k.eq_ignore_ascii_case(&form.kind))
}

/// Deterministic form choice for `--only-name`: exact full name / object.form
/// / form name (and object name when the object has a single form) first, then
/// the first substring match in the sorted form list.
fn select_only_name(forms: &[FormRef], needle: &str) -> Option<Vec<FormRef>> {
    let needle = needle.trim();
    if needle.is_empty() {
        return None;
    }
    let exact: Vec<FormRef> = forms
        .iter()
        .filter(|f| {
            f.full_name().eq_ignore_ascii_case(needle)
                || f.object_form().eq_ignore_ascii_case(needle)
                || f.form.eq_ignore_ascii_case(needle)
        })
        .cloned()
        .collect();
    if !exact.is_empty() {
        return Some(vec![exact[0].clone()]);
    }
    forms
        .iter()
        .find(|f| {
            contains_ci(&f.full_name(), needle)
                || contains_ci(&f.object, needle)
                || contains_ci(&f.form, needle)
        })
        .map(|f| vec![f.clone()])
}

// ---------------------------------------------------------------------------
// Curated canary set
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CanaryForm {
    kind: &'static str,
    object: &'static str,
    form: &'static str,
}

/// Curated canary forms covering the top error categories observed on the
/// UAT 2.2.31.1 probe (W26-17/W28): compiled/image-only common modules and
/// BSL platform gaps, query/`ТаблицаЗначений` parameters, DCS/report forms,
/// object-form context/attributes, catalog/document/item/list forms and the
/// forms that open cleanly. Selected deterministically in this order; entries
/// absent from the loaded configuration are reported as skipped.
const CANARY: &[CanaryForm] = &[
    // --- compiled/image-only common modules (form list/item/records/processing) ---
    CanaryForm { kind: "Catalog", object: "уатАЗС", form: "ФормаВыбора" },
    CanaryForm { kind: "AccumulationRegister", object: "уатСписаниеАгрегатов", form: "ФормаСписка" },
    CanaryForm { kind: "AccumulationRegister", object: "уатБилетыНаСкладах", form: "ФормаСписка" },
    CanaryForm { kind: "Catalog", object: "уатБилеты", form: "ФормаЭлемента" },
    CanaryForm { kind: "Document", object: "уатАвансовыйОтчет", form: "ФормаДокумента" },
    CanaryForm { kind: "Catalog", object: "Сотрудники", form: "ФормаСписка" },
    CanaryForm { kind: "Catalog", object: "Валюты", form: "ФормаЭлемента" },
    // --- query / ТаблицаЗначений / missing field / empty query ---
    CanaryForm { kind: "Document", object: "ЭлектроннаяСопроводительнаяВедомость", form: "Водитель" },
    CanaryForm { kind: "Catalog", object: "ГруппыДоступа", form: "ФормаСписка" },
    CanaryForm { kind: "Catalog", object: "ШагиБюджетныхПроцессов", form: "ФормаСписка" },
    // --- iteration / collection / value-type method gaps ---
    CanaryForm { kind: "Catalog", object: "КонтактныеЛица", form: "ФормаСписка" },
    CanaryForm { kind: "Catalog", object: "Календари", form: "РасписаниеРаботы" },
    CanaryForm { kind: "Catalog", object: "БанковскиеСчета", form: "ФормаСписка" },
    CanaryForm { kind: "Catalog", object: "БанковскиеСчета", form: "ФормаВыбора" },
    CanaryForm { kind: "Catalog", object: "ВидыДокументовЭДО", form: "ФормаЭлемента" },
    CanaryForm { kind: "Catalog", object: "Календари", form: "ФормаЭлемента" },
    CanaryForm { kind: "Catalog", object: "ItobМестоположенияПоУмолчанию", form: "ФормаОпределенияПоложения" },
    CanaryForm { kind: "BusinessProcess", object: "Задание", form: "ДействиеВыполнить" },
    // --- DCS / КомпоновщикНастроекКомпоновкиДанных ---
    CanaryForm { kind: "Catalog", object: "уатТС", form: "ФормаЗаполнения" },
    CanaryForm { kind: "Catalog", object: "ЗакладкиВзаимодействий", form: "ФормаЭлемента" },
    CanaryForm { kind: "Catalog", object: "ВидыКонтактнойИнформации", form: "ФормаВыбораГруппы" },
    CanaryForm { kind: "Catalog", object: "Новости", form: "ФормаКартинки" },
    // --- clean report forms with command execution ---
    CanaryForm { kind: "Report", object: "АнализОпроса", form: "ФормаОтчета" },
    CanaryForm { kind: "Report", object: "АнализЖурналаРегистрации", form: "СведенияОРегламентномЗадании" },
    // --- platform / cancelled / open_failed forms ---
    CanaryForm { kind: "Catalog", object: "РассылкиОтчетов", form: "ФормаСписка" },
    CanaryForm { kind: "Catalog", object: "Заметки", form: "МоиЗаметки" },
    CanaryForm { kind: "DataProcessor", object: "ВводКонтактнойИнформации", form: "ВводАдресаВСвободнойФорме" },
    CanaryForm { kind: "DataProcessor", object: "ДоступныеАнкеты", form: "АрхивАнкет" },
    CanaryForm { kind: "AccumulationRegister", object: "уатВыработкаАгрегатов", form: "ФормаСписка" },
    CanaryForm { kind: "Catalog", object: "ВариантыОтчетов", form: "СбросНастроекРазмещения" },
    CanaryForm { kind: "DataProcessor", object: "ВзаимодействиеМПЭПД", form: "ВыборДействияПоДокументу" },
    CanaryForm { kind: "Catalog", object: "ВнешниеКомпоненты", form: "ПоискКомпонентыНаПортале1СИТС" },
    // --- clean open + command errors (regression guards) ---
    CanaryForm { kind: "Catalog", object: "ItobТерминалы", form: "ФормаСписка" },
    CanaryForm { kind: "Catalog", object: "ItobВариантыДинамическогоОформления", form: "ФормаЭлемента" },
    CanaryForm { kind: "BusinessProcess", object: "уатСогласование", form: "ФормаБизнесПроцесса" },
    CanaryForm { kind: "Catalog", object: "ItobМестоположенияПоУмолчанию", form: "ФормаЭлемента" },
    // --- clean forms across kinds / result tables ---
    CanaryForm { kind: "Catalog", object: "ItobRFIDКарты", form: "ФормаЭлемента" },
    CanaryForm { kind: "Document", object: "ItobВыбытиеМобильныхУстройств", form: "ФормаДокумента" },
    CanaryForm { kind: "DataProcessor", object: "ItobИмпортНаселенныхПунктов", form: "Форма" },
    CanaryForm { kind: "DataProcessor", object: "ЭлектронныеПеревозочныеДокументы", form: "ФормаНастройкиПоиска" },
    CanaryForm { kind: "Catalog", object: "уатГеозоны_уэ", form: "ФормаВыбораЦвета" },
    CanaryForm { kind: "Document", object: "уатЗаказГрузоотправителя", form: "ФормаРазбиенияНаЭтапы" },
    CanaryForm { kind: "InformationRegister", object: "ВерсииПодсистем", form: "ФормаЗаписи" },
    CanaryForm { kind: "ExchangePlan", object: "ItobЗаполнениеПоДаннымТрекеров", form: "ФормаСписка" },
    CanaryForm { kind: "BusinessProcess", object: "уатСогласование", form: "ФормаВыбора" },
    CanaryForm { kind: "Catalog", object: "СертификатыКлючейЭлектроннойПодписиИШифрования", form: "ПросмотрДанных" },
    CanaryForm { kind: "Catalog", object: "ВерсииФайлов", form: "ФормаВыбора" },
];

fn select_canary(
    entries: &[CanaryForm],
    available: &[FormRef],
) -> (Vec<FormRef>, Vec<String>) {
    let index: BTreeMap<(String, String, String), &FormRef> = available
        .iter()
        .map(|f| {
            (
                (
                    f.kind.to_lowercase(),
                    f.object.to_lowercase(),
                    f.form.to_lowercase(),
                ),
                f,
            )
        })
        .collect();
    let mut selected: Vec<FormRef> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for entry in entries {
        let key = (
            entry.kind.to_lowercase(),
            entry.object.to_lowercase(),
            entry.form.to_lowercase(),
        );
        match index.get(&key) {
            Some(found) if found.kind.eq_ignore_ascii_case(entry.kind) => {
                if !selected.iter().any(|f| {
                    f.kind.eq_ignore_ascii_case(&found.kind)
                        && f.object.eq_ignore_ascii_case(&found.object)
                        && f.form.eq_ignore_ascii_case(&found.form)
                }) {
                    selected.push((*found).clone());
                }
            }
            _ => missing.push(format!("{}.{}.{}", entry.kind, entry.object, entry.form)),
        }
    }
    (selected, missing)
}

// ---------------------------------------------------------------------------
// Error category normalization
// ---------------------------------------------------------------------------

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Normalizes an error message into a stable category bucket: first non-empty
/// line only, digit runs replaced by `N`, double-quoted and «guillemet»
/// arguments replaced by placeholders, whitespace collapsed and truncated.
fn normalize_category(message: &str) -> String {
    let first = message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first.is_empty() {
        return "(empty)".to_string();
    }
    let mut out = String::new();
    let mut chars = first.chars().peekable();
    let mut in_digits = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('N');
                in_digits = true;
            }
            continue;
        }
        in_digits = false;
        match c {
            '"' => {
                for d in chars.by_ref() {
                    if d == '"' {
                        break;
                    }
                }
                out.push_str("\"…\"");
            }
            '«' => {
                for d in chars.by_ref() {
                    if d == '»' {
                        break;
                    }
                }
                out.push_str("«…»");
            }
            _ => out.push(c),
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, MAX_CATEGORY_CHARS)
}

// ---------------------------------------------------------------------------
// Probe execution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct FormRecord {
    kind: String,
    object: String,
    form: String,
    /// `clean`, `with_error` or `failed`.
    status: &'static str,
    open_error: Option<String>,
    module_error: Option<String>,
    cmd_action: Option<String>,
    /// `ok`, `err` or `cancelled`.
    cmd_status: Option<&'static str>,
    cmd_error: Option<String>,
    cancelled: bool,
    result_rows: Option<usize>,
    messages: Vec<String>,
    elapsed_ms: u64,
}

#[derive(Debug, Default, Clone)]
struct Stats {
    tested: usize,
    opened: usize,
    open_clean: usize,
    open_with_error: usize,
    open_failed: usize,
    cmd_tried: usize,
    cmd_ok: usize,
    cmd_err: usize,
    categories: BTreeMap<String, usize>,
    open_categories: BTreeMap<String, usize>,
    cmd_categories: BTreeMap<String, usize>,
}

impl Stats {
    fn add_open_category(&mut self, category: String) {
        *self.open_categories.entry(category.clone()).or_insert(0) += 1;
        *self.categories.entry(category).or_insert(0) += 1;
    }

    fn add_cmd_category(&mut self, category: String) {
        *self.cmd_categories.entry(category.clone()).or_insert(0) += 1;
        *self.categories.entry(category).or_insert(0) += 1;
    }
}

fn cap_messages(messages: &[String]) -> Vec<String> {
    messages
        .iter()
        .filter(|m| !m.trim().is_empty())
        .take(MAX_MESSAGES_PER_FORM)
        .map(|m| truncate_chars(m.trim(), MAX_MESSAGE_CHARS))
        .collect()
}

fn probe_forms(db: &mut remove_1c::core::Db, cases: &[FormRef], cmd_max: usize) -> (Vec<FormRecord>, Stats) {
    let mut records = Vec::with_capacity(cases.len());
    let mut stats = Stats::default();
    for case in cases {
        let started = Instant::now();
        stats.tested += 1;
        match ObjectForm::open(db, &case.object, Some(&case.form)) {
            Ok(mut form) => {
                stats.opened += 1;
                let module_error = form
                    .model
                    .module_error
                    .clone()
                    .or_else(|| form.object_module_error.clone());
                let mut record = FormRecord {
                    kind: case.kind.clone(),
                    object: case.object.clone(),
                    form: case.form.clone(),
                    status: "clean",
                    open_error: form.open_error.clone(),
                    module_error: module_error.clone(),
                    cmd_action: None,
                    cmd_status: None,
                    cmd_error: None,
                    cancelled: form.cancelled,
                    result_rows: form.result_table.as_ref().map(|t| t.row_count()),
                    messages: cap_messages(&form.messages),
                    elapsed_ms: 0,
                };
                if let Some(err) = &form.open_error {
                    stats.open_with_error += 1;
                    record.status = "with_error";
                    stats.add_open_category(normalize_category(err));
                } else if let Some(err) = &module_error {
                    stats.open_with_error += 1;
                    record.status = "with_error";
                    stats.add_open_category(format!("module_error: {}", normalize_category(err)));
                } else {
                    stats.open_clean += 1;
                }
                if stats.cmd_tried < cmd_max {
                    if let Some(cmd) = form.executable_commands().into_iter().next() {
                        stats.cmd_tried += 1;
                        record.cmd_action = Some(cmd.action.clone());
                        match form.apply_command(&cmd.action, db) {
                            Ok(()) => {
                                stats.cmd_ok += 1;
                                record.cmd_status = Some("ok");
                                record.cancelled = form.cancelled;
                                record.cmd_error = form.last_error.clone();
                            }
                            Err(e) => {
                                let text = e.to_string();
                                if form.cancelled {
                                    stats.cmd_ok += 1;
                                    record.cmd_status = Some("cancelled");
                                    record.cancelled = true;
                                } else {
                                    stats.cmd_err += 1;
                                    record.cmd_status = Some("err");
                                    record.cmd_error = Some(text.clone());
                                    stats.add_cmd_category(format!(
                                        "cmd: {}",
                                        normalize_category(&text)
                                    ));
                                }
                            }
                        }
                        record.messages = cap_messages(&form.messages);
                        record.result_rows = form.result_table.as_ref().map(|t| t.row_count());
                    }
                }
                record.elapsed_ms = started.elapsed().as_millis() as u64;
                records.push(record);
            }
            Err(e) => {
                stats.open_failed += 1;
                let text = e.to_string();
                stats.add_open_category(format!(
                    "open_failed: {}",
                    normalize_category(&text)
                ));
                records.push(FormRecord {
                    kind: case.kind.clone(),
                    object: case.object.clone(),
                    form: case.form.clone(),
                    status: "failed",
                    open_error: Some(text),
                    module_error: None,
                    cmd_action: None,
                    cmd_status: None,
                    cmd_error: None,
                    cancelled: false,
                    result_rows: None,
                    messages: Vec::new(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                });
            }
        }
    }
    (records, stats)
}

// ---------------------------------------------------------------------------
// JSON output (no external dependency)
// ---------------------------------------------------------------------------

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt_str(value: Option<&str>) -> String {
    match value {
        Some(v) => json_escape(v),
        None => "null".to_string(),
    }
}

fn json_categories(map: &BTreeMap<String, usize>, top: Option<usize>) -> String {
    let mut items: Vec<(&String, &usize)> = map.iter().collect();
    items.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    if let Some(top) = top {
        items.truncate(top);
    }
    let body: Vec<String> = items
        .iter()
        .map(|(cat, count)| {
            format!(
                "{{\"category\":{},\"count\":{}}}",
                json_escape(cat),
                count
            )
        })
        .collect();
    format!("[{}]", body.join(","))
}

#[allow(clippy::too_many_arguments)]
fn render_json(
    config_input: &str,
    config_path: &Path,
    args: &Args,
    total_forms: usize,
    loaded_objects: usize,
    load_ms: u64,
    probe_ms: u64,
    selected_forms: usize,
    canary_missing: &[String],
    stats: &Stats,
    records: &[FormRecord],
) -> String {
    let mut out = String::new();
    out.push('{');
    out.push_str(&format!("\"config\":{},", json_escape(config_input)));
    out.push_str(&format!(
        "\"config_path\":{},",
        json_escape(&config_path.display().to_string())
    ));
    out.push_str(&format!("\"canary\":{},", args.canary));
    out.push_str(&format!("\"loaded_objects\":{},", loaded_objects));
    out.push_str(&format!("\"total_forms\":{},", total_forms));
    out.push_str(&format!("\"selected_forms\":{},", selected_forms));
    out.push_str(&format!("\"load_ms\":{},", load_ms));
    out.push_str(&format!("\"probe_ms\":{},", probe_ms));
    out.push_str(&format!("\"total_ms\":{},", load_ms + probe_ms));
    out.push_str(&format!("\"offset\":{},", args.offset));
    out.push_str(&format!(
        "\"limit\":{},",
        args.limit.map(|v| v.to_string()).unwrap_or_else(|| "null".to_string())
    ));
    out.push_str(&format!(
        "\"cmd_max\":{},",
        if args.cmd_max == usize::MAX {
            "null".to_string()
        } else {
            args.cmd_max.to_string()
        }
    ));
    out.push_str(&format!("\"top\":{},", args.top));
    out.push_str(&format!(
        "\"kinds\":[{}],",
        args.kinds
            .iter()
            .map(|k| json_escape(k))
            .collect::<Vec<_>>()
            .join(",")
    ));
    out.push_str(&format!(
        "\"filter\":{},",
        json_opt_str(args.filter.as_deref())
    ));
    out.push_str(&format!(
        "\"only_name\":{},",
        json_opt_str(args.only_name.as_deref())
    ));
    out.push_str("\"counts\":{");
    out.push_str(&format!("\"tested\":{},", stats.tested));
    out.push_str(&format!("\"opened\":{},", stats.opened));
    out.push_str(&format!("\"open_clean\":{},", stats.open_clean));
    out.push_str(&format!("\"open_with_error\":{},", stats.open_with_error));
    out.push_str(&format!("\"open_failed\":{},", stats.open_failed));
    out.push_str(&format!("\"cmd_tried\":{},", stats.cmd_tried));
    out.push_str(&format!("\"cmd_ok\":{},", stats.cmd_ok));
    out.push_str(&format!("\"cmd_err\":{}", stats.cmd_err));
    out.push_str("},");
    out.push_str(&format!(
        "\"top_categories\":{},",
        json_categories(&stats.categories, Some(args.top))
    ));
    out.push_str(&format!(
        "\"categories\":{},",
        json_categories(&stats.categories, None)
    ));
    out.push_str(&format!(
        "\"open_categories\":{},",
        json_categories(&stats.open_categories, None)
    ));
    out.push_str(&format!(
        "\"cmd_categories\":{},",
        json_categories(&stats.cmd_categories, None)
    ));
    out.push_str(&format!(
        "\"canary_missing\":[{}],",
        canary_missing
            .iter()
            .map(|s| json_escape(s))
            .collect::<Vec<_>>()
            .join(",")
    ));
    out.push_str("\"forms\":[");
    for (index, r) in records.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"kind\":{},\"object\":{},\"form\":{},\"full_name\":{},\"status\":{},\"open_error\":{},\"module_error\":{},\"cmd_action\":{},\"cmd_status\":{},\"cmd_error\":{},\"cancelled\":{},\"result_rows\":{},\"messages\":[{}],\"elapsed_ms\":{}}}",
            json_escape(&r.kind),
            json_escape(&r.object),
            json_escape(&r.form),
            json_escape(&format!("{}.{}.{}", r.kind, r.object, r.form)),
            json_escape(r.status),
            json_opt_str(r.open_error.as_deref()),
            json_opt_str(r.module_error.as_deref()),
            json_opt_str(r.cmd_action.as_deref()),
            json_opt_str(r.cmd_status),
            json_opt_str(r.cmd_error.as_deref()),
            r.cancelled,
            r.result_rows
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".to_string()),
            r.messages
                .iter()
                .map(|m| json_escape(m))
                .collect::<Vec<_>>()
                .join(","),
            r.elapsed_ms
        ));
    }
    out.push_str("]}");
    out
}

// ---------------------------------------------------------------------------
// Text output
// ---------------------------------------------------------------------------

fn print_trace(records: &[FormRecord]) {
    for r in records {
        println!(
            "trace: {}.{}.{} [{}] elapsed_ms={}",
            r.kind,
            r.object,
            r.form,
            r.status,
            r.elapsed_ms
        );
        if let Some(err) = &r.open_error {
            println!("  open_error: {}", err.lines().collect::<Vec<_>>().join("\n              "));
        }
        if let Some(err) = &r.module_error {
            println!("  module_error: {}", err.lines().collect::<Vec<_>>().join("\n                "));
        }
        if let Some(action) = &r.cmd_action {
            println!(
                "  cmd: {} -> {} rows={} cancelled={}",
                action,
                r.cmd_status.unwrap_or("-"),
                r.result_rows
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                r.cancelled
            );
        }
        if let Some(err) = &r.cmd_error {
            if r.cmd_status == Some("err") || r.cmd_status.is_none() {
                println!("  cmd_error: {}", err.lines().collect::<Vec<_>>().join("\n             "));
            }
        }
        if !r.messages.is_empty() {
            println!("  messages: {}", r.messages.join(" | "));
        }
    }
}

fn sorted_categories(map: &BTreeMap<String, usize>, top: usize) -> Vec<(String, usize)> {
    let mut items: Vec<(String, usize)> = map.iter().map(|(k, v)| (k.clone(), *v)).collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    items.truncate(top);
    items
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(&raw) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("forms_probe: {}", e);
            eprintln!("{}", usage());
            std::process::exit(2);
        }
    };
    if args.help {
        print!("{}", usage());
        return;
    }
    let Some(config_input) = args.config.clone() else {
        eprintln!("forms_probe: --config is required");
        eprintln!("{}", usage());
        std::process::exit(2);
    };
    let path = match resolve_config(&config_input) {
        Ok(path) => path,
        Err(e) => {
            eprintln!("forms_probe: {}", e);
            std::process::exit(2);
        }
    };

    let load_started = Instant::now();
    let mut session = match open_session(&path) {
        Ok(session) => session,
        Err(e) => {
            eprintln!("forms_probe: failed to load {}: {}", path.display(), e);
            std::process::exit(1);
        }
    };
    let load_ms = load_started.elapsed().as_millis() as u64;
    let loaded_objects = session.db.config.objects.len();
    let all_forms = enumerate_forms(&session.db.config);
    let total_forms = all_forms.len();

    // Selection: canary (curated order) or deterministic sorted enumeration.
    let (mut selected, canary_missing): (Vec<FormRef>, Vec<String>) = if args.canary {
        select_canary(CANARY, &all_forms)
    } else {
        (all_forms.clone(), Vec::new())
    };
    selected.retain(|f| matches_kinds(f, &args.kinds) && args.filter.as_deref().map(|s| matches_filter(f, s)).unwrap_or(true));
    if let Some(only) = args.only_name.as_deref() {
        // `--only-name` narrows the (filtered) selection to a single form.
        selected = select_only_name(&selected, only).unwrap_or_default();
    } else if !args.canary {
        sort_forms(&mut selected);
    }
    if args.offset > 0 {
        selected = selected.into_iter().skip(args.offset).collect();
    }
    if let Some(limit) = args.limit {
        selected.truncate(limit);
    }
    let selected_forms = selected.len();

    if !args.json && !canary_missing.is_empty() {
        for missing in &canary_missing {
            println!("note: canary form not found (skipped): {}", missing);
        }
    }

    let probe_started = Instant::now();
    let (records, stats) = probe_forms(&mut session.db, &selected, args.cmd_max);
    let probe_ms = probe_started.elapsed().as_millis() as u64;

    let json = render_json(
        &config_input,
        &path,
        &args,
        total_forms,
        loaded_objects,
        load_ms,
        probe_ms,
        selected_forms,
        &canary_missing,
        &stats,
        &records,
    );

    if let Some(out) = args.out.as_deref() {
        let out_path = PathBuf::from(out);
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    eprintln!("forms_probe: cannot create {}: {}", parent.display(), e);
                    std::process::exit(1);
                }
            }
        }
        if let Err(e) = std::fs::write(&out_path, &json) {
            eprintln!("forms_probe: cannot write {}: {}", out_path.display(), e);
            std::process::exit(1);
        }
    }

    if args.json {
        println!("{}", json);
        return;
    }

    if args.trace {
        print_trace(&records);
    }
    println!(
        "config: {} -> {} (objects={} forms={} load={:.2}s)",
        config_input,
        path.display(),
        loaded_objects,
        total_forms,
        load_ms as f64 / 1000.0
    );
    if args.canary {
        println!(
            "canary: selected={} missing={}",
            selected_forms,
            canary_missing.len()
        );
    }
    println!(
        "selection: offset={} limit={} kind=[{}] filter={:?} only-name={:?} cmd-max={}",
        args.offset,
        args.limit.map(|v| v.to_string()).unwrap_or_else(|| "none".to_string()),
        args.kinds.join(","),
        args.filter.as_deref().unwrap_or(""),
        args.only_name.as_deref().unwrap_or(""),
        if args.cmd_max == usize::MAX {
            "one-per-form".to_string()
        } else {
            args.cmd_max.to_string()
        }
    );
    println!(
        "summary: tested={} opened={} open_clean={} open_with_error={} open_failed={} cmd_tried={} cmd_ok={} cmd_err={}",
        stats.tested,
        stats.opened,
        stats.open_clean,
        stats.open_with_error,
        stats.open_failed,
        stats.cmd_tried,
        stats.cmd_ok,
        stats.cmd_err
    );
    let top = sorted_categories(&stats.categories, args.top);
    if top.is_empty() {
        println!("top categories ({}): none", args.top);
    } else {
        println!("top categories ({}):", args.top);
        for (category, count) in &top {
            println!("  {:5}  {}", count, category);
        }
    }
    println!(
        "elapsed: load={:.2}s probe={:.2}s total={:.2}s",
        load_ms as f64 / 1000.0,
        probe_ms as f64 / 1000.0,
        (load_ms + probe_ms) as f64 / 1000.0
    );
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn s(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn parse_args_defaults_and_all_flags() {
        let args = parse_args(&s(&["--config", "UAT"])).unwrap();
        assert_eq!(args.config.as_deref(), Some("UAT"));
        assert_eq!(args.offset, 0);
        assert_eq!(args.limit, None);
        assert_eq!(args.cmd_max, usize::MAX);
        assert!(args.kinds.is_empty());
        assert!(!args.canary);
        assert!(!args.trace);
        assert!(!args.json);
        assert_eq!(args.top, 15);
        assert_eq!(args.out, None);

        let args = parse_args(&s(&[
            "--config=ZUP",
            "--offset",
            "10",
            "--limit=20",
            "--cmd-max",
            "5",
            "--kind",
            "report,dataprocessor",
            "--kind",
            "Catalog",
            "--filter",
            "Обмен",
            "--only-name",
            "Форма",
            "--trace",
            "--top",
            "7",
            "--json",
            "--out",
            "out.json",
            "--canary",
        ]))
        .unwrap();
        assert_eq!(args.config.as_deref(), Some("ZUP"));
        assert_eq!(args.offset, 10);
        assert_eq!(args.limit, Some(20));
        assert_eq!(args.cmd_max, 5);
        assert_eq!(args.kinds, vec!["Report", "DataProcessor", "Catalog"]);
        assert_eq!(args.filter.as_deref(), Some("Обмен"));
        assert_eq!(args.only_name.as_deref(), Some("Форма"));
        assert!(args.trace);
        assert_eq!(args.top, 7);
        assert!(args.json);
        assert_eq!(args.out.as_deref(), Some("out.json"));
        assert!(args.canary);
    }

    #[test]
    fn parse_args_rejects_bad_usage() {
        assert!(parse_args(&s(&["--bogus"])).is_err());
        assert!(parse_args(&s(&["--config"])).is_err());
        assert!(parse_args(&s(&["--offset", "abc"])).is_err());
        assert!(parse_args(&s(&["--limit", "-1"])).is_err());
        assert!(parse_args(&s(&["--kind", "NoSuchKind"])).is_err());
        assert!(parse_args(&s(&["--trace=1"])).is_err());
        let err = parse_args(&s(&["--kind", "Report,Bogus"])).unwrap_err();
        assert!(err.contains("Bogus"), "{}", err);
        assert!(parse_args(&s(&["--help"])).unwrap().help);
        assert!(parse_args(&s(&["-h"])).unwrap().help);
    }

    #[test]
    fn kind_aliases_are_case_insensitive_and_complete() {
        assert_eq!(parse_kind("report"), Some("Report"));
        assert_eq!(parse_kind("DATAPROCESSOR"), Some("DataProcessor"));
        assert_eq!(parse_kind("document"), Some("Document"));
        assert_eq!(parse_kind("Catalog"), Some("Catalog"));
        assert_eq!(parse_kind("Unknown"), None);
        for kind in ALL_KINDS {
            assert_eq!(parse_kind(kind), Some(*kind), "round-trip {}", kind);
        }
        // Every ObjectKind variant maps to a name parse_kind accepts.
        for kind in [
            ObjectKind::Catalog,
            ObjectKind::Document,
            ObjectKind::DocumentJournal,
            ObjectKind::BusinessProcess,
            ObjectKind::Task,
            ObjectKind::Enumeration,
            ObjectKind::AccumulationRegister,
            ObjectKind::InformationRegister,
            ObjectKind::Report,
            ObjectKind::DataProcessor,
            ObjectKind::Constant,
            ObjectKind::ChartOfAccounts,
            ObjectKind::ChartOfCharacteristicTypes,
            ObjectKind::ChartOfCalculationTypes,
            ObjectKind::AccountingRegister,
            ObjectKind::CalculationRegister,
            ObjectKind::ExchangePlan,
            ObjectKind::FilterCriterion,
            ObjectKind::Sequence,
            ObjectKind::ExternalDataSource,
        ] {
            let name = kind_name(&kind);
            assert_eq!(parse_kind(name), Some(name), "kind {}", name);
        }
        assert_eq!(ALL_KINDS.len(), 20);
    }

    #[test]
    fn alias_file_names_map_to_real_configs() {
        assert_eq!(alias_file_name("UAT"), Some("UATProf_2.2.31.1.cf"));
        assert_eq!(alias_file_name(" zup "), Some("HRM_3_1_40_24_cf.cf"));
        assert_eq!(alias_file_name("Upp"), Some("Enterprise_1_3_290_1_cf.cf"));
        assert_eq!(alias_file_name("InfoBaseClone"), None);
        assert_eq!(alias_file_name(r"C:\tmp\x.cf"), None);
    }

    #[test]
    fn resolve_config_finds_aliases_nested_files_and_directories() {
        let root = std::env::temp_dir().join(format!(
            "forms_probe_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let nested = root.join("УАТ папка").join("config");
        std::fs::create_dir_all(&nested).unwrap();
        let uat = nested.join("UATProf_2.2.31.1.cf");
        std::fs::write(&uat, b"stub").unwrap();
        let direct = root.join("direct.cf");
        std::fs::write(&direct, b"stub").unwrap();
        let base_dir = root.join("BaseClone");
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::write(base_dir.join("1Cv8.1CD"), b"stub").unwrap();
        let empty_dir = root.join("Empty");
        std::fs::create_dir_all(&empty_dir).unwrap();

        // Alias resolves the nested file deterministically.
        let resolved = resolve_config_in("uat", &root).unwrap();
        assert_eq!(resolved, uat);
        // Unknown alias is treated as a path and reported missing.
        assert!(resolve_config_in("ZUP", &root).is_err());
        // Direct file path is accepted as-is.
        assert_eq!(resolve_config_in(direct.to_str().unwrap(), &root).unwrap(), direct);
        // Bare file name is looked up in the config directory.
        assert_eq!(resolve_config_in("direct.cf", &root).unwrap(), direct);
        // Directory resolves to its 1Cv8.1CD.
        assert_eq!(
            resolve_config_in(base_dir.to_str().unwrap(), &root).unwrap(),
            base_dir.join("1Cv8.1CD")
        );
        assert!(resolve_config_in(empty_dir.to_str().unwrap(), &root).is_err());
        assert!(resolve_config_in("missing.cf", &root).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sort_forms_is_deterministic_by_kind_object_form() {
        let mut forms = vec![
            FormRef { kind: "Report".into(), object: "Б".into(), form: "Форма2".into() },
            FormRef { kind: "Catalog".into(), object: "Я".into(), form: "Форма".into() },
            FormRef { kind: "Report".into(), object: "А".into(), form: "Форма".into() },
            FormRef { kind: "Report".into(), object: "Б".into(), form: "Форма1".into() },
            FormRef { kind: "DataProcessor".into(), object: "В".into(), form: "Форма".into() },
        ];
        let original = forms.clone();
        sort_forms(&mut forms);
        let names: Vec<String> = forms.iter().map(|f| f.full_name()).collect();
        assert_eq!(
            names,
            vec![
                "Catalog.Я.Форма",
                "DataProcessor.В.Форма",
                "Report.А.Форма",
                "Report.Б.Форма1",
                "Report.Б.Форма2",
            ]
        );
        let mut again = original;
        sort_forms(&mut again);
        assert_eq!(forms, again);
    }

    #[test]
    fn filter_and_only_name_selection() {
        let forms = vec![
            FormRef { kind: "Report".into(), object: "ОбменСГИСЭПД".into(), form: "ДобавитьОписаниеДополнительныхРеквизитов".into() },
            FormRef { kind: "Report".into(), object: "ОбменСГИСЭПД".into(), form: "Форма".into() },
            FormRef { kind: "DataProcessor".into(), object: "ОбменДанными".into(), form: "Форма".into() },
        ];
        let filtered: Vec<FormRef> = forms
            .iter()
            .filter(|f| matches_filter(f, "обменсгисэпд") && matches_kinds(f, &["report".to_string()]))
            .cloned()
            .collect();
        assert_eq!(filtered.len(), 2);
        // Exact full name wins over substring matches.
        let one = select_only_name(&forms, "DataProcessor.ОбменДанными.Форма").unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].object, "ОбменДанными");
        // Ambiguous bare form name picks the first in deterministic order.
        let one = select_only_name(&forms, "Форма").unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].object, "ОбменСГИСЭПД");
        // Exact form name narrows to the single object.
        let one = select_only_name(&forms, "ДобавитьОписаниеДополнительныхРеквизитов").unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].form, "ДобавитьОписаниеДополнительныхРеквизитов");
        // Substring fallback.
        let one = select_only_name(&forms, "ОбменДанными").unwrap();
        assert_eq!(one[0].kind, "DataProcessor");
        assert!(select_only_name(&forms, "нет-такой-формы").is_none());
    }

    #[test]
    fn category_normalization_replaces_numbers_and_quoted_arguments() {
        assert_eq!(
            normalize_category("индекс 1 вне границ массива"),
            "индекс N вне границ массива"
        );
        assert_eq!(
            normalize_category("поле \"Цена\" не найдено в строке 12"),
            "поле \"…\" не найдено в строке N"
        );
        assert_eq!(
            normalize_category("Команда «Печать (1)» не найдена"),
            "Команда «…» не найдена"
        );
        assert_eq!(
            normalize_category("  первая строка 42  \nвторая строка 7"),
            "первая строка N"
        );
        assert_eq!(
            normalize_category("ошибка 'x' в поле \"a\" и ещё   пробелы"),
            "ошибка 'x' в поле \"…\" и ещё пробелы"
        );
        assert_eq!(normalize_category(""), "(empty)");
        assert_eq!(normalize_category("  \n\t"), "(empty)");
        // Quoted arguments collapse into one bucket, unquoted trailing names stay distinct.
        assert_eq!(
            normalize_category("поле не найдено: \"ОписаниеДопРеквизитов\""),
            normalize_category("поле не найдено: \"ТаблицаДанных\"")
        );
        assert_ne!(
            normalize_category("поле не найдено: ОписаниеДопРеквизитов"),
            normalize_category("поле не найдено: ТаблицаДанных")
        );
        assert_eq!(
            normalize_category("ошибка в строке 12"),
            normalize_category("ошибка в строке 345")
        );
        // Long lines are truncated on a char boundary.
        let long = format!("ошибка {}", "я".repeat(400));
        let cat = normalize_category(&long);
        assert!(cat.chars().count() <= MAX_CATEGORY_CHARS);
        assert!(cat.ends_with('…'));
    }

    #[test]
    fn canary_selection_skips_missing_and_wrong_kind() {
        let available = vec![
            FormRef { kind: "Report".into(), object: "ОбменСГИСЭПД".into(), form: "Форма".into() },
            FormRef { kind: "DataProcessor".into(), object: "Обработка1".into(), form: "Форма".into() },
        ];
        let entries = [
            CanaryForm { kind: "Report", object: "ОбменСГИСЭПД", form: "Форма" },
            CanaryForm { kind: "Catalog", object: "Обработка1", form: "Форма" }, // wrong kind
            CanaryForm { kind: "Report", object: "Нет", form: "Форма" },
            CanaryForm { kind: "Report", object: "ОбменСГИСЭПД", form: "Форма" }, // duplicate
            CanaryForm { kind: "DataProcessor", object: "Обработка1", form: "Форма" },
        ];
        let (selected, missing) = select_canary(&entries, &available);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].object, "ОбменСГИСЭПД");
        assert_eq!(selected[1].object, "Обработка1");
        assert_eq!(
            missing,
            vec!["Catalog.Обработка1.Форма", "Report.Нет.Форма"]
        );
    }

    #[test]
    fn canary_selection_distinguishes_kinds_with_same_object_and_form() {
        // Real UAT has both AccumulationRegister.X.ФормаСписка and
        // Document.X.ФормаСписка; the canary index must key on kind too.
        let available = vec![
            FormRef { kind: "Document".into(), object: "уатСписаниеАгрегатов".into(), form: "ФормаСписка".into() },
            FormRef { kind: "AccumulationRegister".into(), object: "уатСписаниеАгрегатов".into(), form: "ФормаСписка".into() },
        ];
        let entries = [
            CanaryForm { kind: "AccumulationRegister", object: "уатСписаниеАгрегатов", form: "ФормаСписка" },
            CanaryForm { kind: "Document", object: "уатСписаниеАгрегатов", form: "ФормаСписка" },
        ];
        let (selected, missing) = select_canary(&entries, &available);
        assert!(missing.is_empty(), "{:?}", missing);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].kind, "AccumulationRegister");
        assert_eq!(selected[1].kind, "Document");
    }

    #[test]
    fn canary_list_is_curated_and_unique() {
        // Curated set size (~30-50) and unique (kind, object, form) entries.
        assert!(
            (30..=50).contains(&CANARY.len()),
            "canary len {} outside 30..=50",
            CANARY.len()
        );
        let mut seen = std::collections::BTreeSet::new();
        for entry in CANARY {
            assert!(
                parse_kind(entry.kind).is_some(),
                "unknown canary kind {}",
                entry.kind
            );
            assert!(
                !entry.object.trim().is_empty() && !entry.form.trim().is_empty(),
                "empty canary object/form"
            );
            let key = format!(
                "{}.{}.{}",
                entry.kind.to_lowercase(),
                entry.object.to_lowercase(),
                entry.form.to_lowercase()
            );
            assert!(seen.insert(key.clone()), "duplicate canary entry {}", key);
        }
        // The canary spans the main categories of objects (open errors, command
        // errors and clean forms).
        for kind in ["Catalog", "Document", "Report", "DataProcessor", "AccumulationRegister", "InformationRegister", "BusinessProcess"] {
            assert!(
                CANARY.iter().any(|c| c.kind == kind),
                "canary has no {} form",
                kind
            );
        }
        // Every canary form is selected when present in the configuration.
        let available: Vec<FormRef> = CANARY
            .iter()
            .map(|c| FormRef {
                kind: c.kind.to_string(),
                object: c.object.to_string(),
                form: c.form.to_string(),
            })
            .collect();
        let (selected, missing) = select_canary(CANARY, &available);
        assert_eq!(selected.len(), CANARY.len());
        assert!(missing.is_empty());
    }

    #[test]
    fn json_escape_and_rendering_are_valid_shapes() {
        assert_eq!(json_escape("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
        assert_eq!(json_escape("поле"), "\"поле\"");
        let mut stats = Stats::default();
        stats.tested = 1;
        stats.open_clean = 1;
        stats.opened = 1;
        let record = FormRecord {
            kind: "Report".into(),
            object: "Отчёт".into(),
            form: "Форма".into(),
            status: "clean",
            open_error: None,
            module_error: None,
            cmd_action: None,
            cmd_status: None,
            cmd_error: None,
            cancelled: false,
            result_rows: None,
            messages: vec![],
            elapsed_ms: 3,
        };
        let args = Args { config: Some("InfoBaseClone".into()), ..Default::default() };
        let text = render_json(
            "InfoBaseClone",
            Path::new(r"C:\x\1Cv8.1CD"),
            &args,
            10,
            2,
            5,
            7,
            1,
            &[],
            &stats,
            &[record],
        );
        assert!(text.starts_with('{') && text.ends_with('}'));
        assert!(text.contains("\"tested\":1"));
        assert!(text.contains("\"cmd_max\":null"));
        assert!(text.contains("\"forms\":[{"));
    }
}
