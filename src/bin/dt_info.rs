//! CLI inspector for 1C infobase dumps (`.dt`).
//!
//! Usage:
//!   dt_info <path-to-dt>              configuration summary (objects by kind)
//!   dt_info <path-to-dt> <folder>     rows of a file store (`Config`, `Params`, ...)
//!   dt_info <path-to-dt> rows [N]     row counts per data table (N shown, default 12)
//!   dt_info <path-to-dt> raw [N]      typed raw-table store stats (all schema
//!                                     tables with rows, top N tables by rows)
//!   dt_info <path-to-1cd> export <out.dt>
//!                                     export a 1Cv8.1CD infobase as a .dt dump

use remove_1c::core::dt_load::{dt_document_from_cd1, flatten_schema_tables};
use remove_1c::core::raw_store::load_raw_tables;
use remove_1c::core::Value;
use remove_1c::meta::loader::{load_configuration_from_dt, load_dt_database, load_dt_plans};
use remove_1c::meta::ObjectKind;
use remove_1c::storage::cd1::Cd1File;
use remove_1c::storage::dt::{read_dt_folder, DtReader, DtValue};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Seek, SeekFrom};
use std::path::Path;

fn describe_value(value: &Option<DtValue>) -> String {
    match value {
        None => "null".to_string(),
        Some(DtValue::Num(n)) => n.to_string(),
        Some(DtValue::Str(s)) => format!("{:?}", s),
        Some(DtValue::Bin(b)) => format!("bin({})", b.len()),
        Some(DtValue::Guid(g)) => format!(
            "guid({})",
            g[..4]
                .iter()
                .map(|x| format!("{:02x}", x))
                .collect::<String>()
        ),
        Some(DtValue::List(items)) => format!("list({})", items.len()),
    }
}

fn describe_row(row: Option<&Vec<Option<DtValue>>>) -> String {
    match row {
        None => String::new(),
        Some(values) => values
            .iter()
            .take(8)
            .map(describe_value)
            .collect::<Vec<_>>()
            .join(", "),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: dt_info <path-to-dt> [folder|rows|raw|plans|import]");
        std::process::exit(2);
    }
    let path = &args[1];
    if args.get(2).map(String::as_str) == Some("export") {
        let Some(out_path) = args.get(3) else {
            eprintln!("usage: dt_info <path-to-1cd> export <out.dt>");
            std::process::exit(2);
        };
        let started = std::time::Instant::now();
        let result: Result<(usize, usize, usize), String> = (|| {
            let source = Cd1File::open(Path::new(path)).map_err(|e| e.to_string())?;
            let document = dt_document_from_cd1(&source)?;
            let config_entries = document
                .folders
                .iter()
                .find(|folder| folder.name == "Config")
                .map(|folder| folder.entries.len())
                .unwrap_or(0);
            let params_entries = document
                .folders
                .iter()
                .find(|folder| folder.name == "Params")
                .map(|folder| folder.entries.len())
                .unwrap_or(0);
            let table_slots = document
                .database
                .as_ref()
                .map(|database| database.tables.len())
                .unwrap_or(0);
            let file = File::create(out_path)
                .map_err(|e| format!("create {}: {}", out_path, e))?;
            let mut out = BufWriter::new(file);
            document.write_to(&mut out)?;
            use std::io::Write;
            out.flush().map_err(|e| format!("flush {}: {}", out_path, e))?;
            Ok((config_entries, params_entries, table_slots))
        })();
        match result {
            Ok((config_entries, params_entries, table_slots)) => {
                let bytes = std::fs::metadata(out_path).map(|m| m.len()).unwrap_or(0);
                println!(
                    "exported {} -> {}: config_entries={} params_entries={} table_slots={} bytes={}",
                    path, out_path, config_entries, params_entries, table_slots, bytes
                );
            }
            Err(e) => {
                eprintln!("error: {}", e);
                std::process::exit(1);
            }
        }
        println!("elapsed: {:.1}s", started.elapsed().as_secs_f64());
        return;
    }
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    };

    if let Some(folder) = args.get(2) {
        if folder == "raw" {
            let max_tables: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(10);
            let mut file = match File::open(path) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            };
            let started = std::time::Instant::now();
            let result: Result<(), String> = (|| {
                let plans = load_dt_plans(&mut file)?;
                let schema_tables = flatten_schema_tables(&plans.schema).len();
                file.seek(SeekFrom::Start(0))
                    .map_err(|e| format!("rewind DT source: {}", e))?;
                let raw_started = std::time::Instant::now();
                let store = load_raw_tables(&mut file, &plans.schema)?;
                let raw_elapsed = raw_started.elapsed().as_secs_f64();
                let prefixed_rows = |kind: &str| -> usize {
                    store
                        .iter()
                        .filter(|(_, t)| t.kind == kind)
                        .map(|(_, t)| t.prefixes.iter().filter(|p| !p.is_empty()).count())
                        .sum()
                };
                println!(
                    "raw: schema_tables={} tables_with_rows={} empty_tables={} rows={} cells={} approx_bytes={} ({:.1} MB) top_level_prefixed_rows={} sub_table_prefixed_rows={} raw_elapsed={:.2}s",
                    schema_tables,
                    store.len(),
                    schema_tables.saturating_sub(store.len()),
                    store.total_rows(),
                    store.total_cells(),
                    store.approx_bytes(),
                    store.approx_bytes() as f64 / (1024.0 * 1024.0),
                    prefixed_rows("N"),
                    prefixed_rows("I"),
                    raw_elapsed
                );
                for table in store.top_tables(max_tables) {
                    println!(
                        "  {:>7} rows {:>3} cols {:>10} B  {:1} {:34} owner={} fields={}",
                        table.row_count(),
                        table.fields.len(),
                        table.approx_bytes(),
                        table.kind,
                        table.name,
                        if table.owner.is_empty() { "-" } else { table.owner.as_str() },
                        table.fields.join(",")
                    );
                }
                Ok(())
            })();
            if let Err(e) = result {
                eprintln!("error: {}", e);
                std::process::exit(1);
            }
            println!("elapsed: {:.1}s", started.elapsed().as_secs_f64());
            return;
        }
        if folder == "import" {
            let mut file = match File::open(path) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            };
            let started = std::time::Instant::now();
            match load_dt_database(&mut file) {
                Ok((config, db, tables)) => {
                    let objects_with_modules = config
                        .objects
                        .iter()
                        .filter(|o| !o.module.trim().is_empty())
                        .count();
                    let forms_with_modules: usize = config
                        .objects
                        .iter()
                        .flat_map(|o| o.forms.iter())
                        .filter(|f| !f.module.trim().is_empty())
                        .count();
                    let total_forms: usize =
                        config.objects.iter().map(|o| o.forms.len()).sum();
                    let forms_with_layout: usize = config
                        .objects
                        .iter()
                        .flat_map(|o| o.forms.iter())
                        .filter(|f| f.layout.is_some())
                        .count();
                    let layout_elements: usize = config
                        .objects
                        .iter()
                        .flat_map(|o| o.forms.iter())
                        .filter_map(|f| f.layout.as_ref())
                        .map(|l| l.elements.len())
                        .sum();
                    let layout_events: usize = config
                        .objects
                        .iter()
                        .flat_map(|o| o.forms.iter())
                        .filter_map(|f| f.layout.as_ref())
                        .map(|l| l.events.len())
                        .sum();
                    println!(
                        "imported: objects={} mapped_tables={} objects_with_modules={} forms={} forms_with_modules={} forms_with_layout={} layout_elements={} layout_events={}",
                        config.objects.len(),
                        tables.len(),
                        objects_with_modules,
                        total_forms,
                        forms_with_modules,
                        forms_with_layout,
                        layout_elements,
                        layout_events
                    );
                    let mut catalogs: Vec<(usize, &str)> = Vec::new();
                    let mut documents: Vec<(usize, &str)> = Vec::new();
                    let mut infos: Vec<(usize, &str)> = Vec::new();
                    let mut movements: Vec<(usize, &str)> = Vec::new();
                    for plan in &tables {
                        match plan.kind {
                            ObjectKind::Catalog => catalogs.push((
                                db.catalog_items(&plan.object).len(),
                                plan.object.as_str(),
                            )),
                            ObjectKind::Document => documents.push((
                                db.documents(&plan.object).len(),
                                plan.object.as_str(),
                            )),
                            ObjectKind::InformationRegister => infos.push((
                                db.information_records(&plan.object).len(),
                                plan.object.as_str(),
                            )),
                            ObjectKind::AccumulationRegister => movements.push((
                                db.register_movements(&plan.object).len(),
                                plan.object.as_str(),
                            )),
                            _ => {}
                        }
                    }
                    let catalog_total: usize = catalogs.iter().map(|c| c.0).sum();
                    let document_total: usize = documents.iter().map(|d| d.0).sum();
                    let info_total: usize = infos.iter().map(|i| i.0).sum();
                    let movement_total: usize = movements.iter().map(|m| m.0).sum();
                    let period_total: usize = tables
                        .iter()
                        .filter(|p| p.kind == ObjectKind::InformationRegister)
                        .map(|p| {
                            db.information_records(&p.object)
                                .iter()
                                .filter(|r| r.period.is_some())
                                .count()
                        })
                        .sum();
                    let constant_total = db
                        .constants
                        .values()
                        .filter(|v| !matches!(v, Value::Undefined))
                        .count();
                    let enumeration_values: usize =
                        db.enumerations.values().map(|v| v.len()).sum();
                    let catalog_tabular_rows: usize = db
                        .catalogs
                        .values()
                        .flat_map(|items| items.iter())
                        .map(|item| item.tabular.values().map(Vec::len).sum::<usize>())
                        .sum();
                    let document_tabular_rows: usize = db
                        .documents
                        .values()
                        .flat_map(|docs| docs.iter())
                        .map(|doc| doc.tabular.values().map(Vec::len).sum::<usize>())
                        .sum();
                    let plan_tabular_sections: usize =
                        tables.iter().map(|t| t.tabular.len()).sum();
                    let object_rows: BTreeMap<&str, usize> = tables
                        .iter()
                        .filter(|p| {
                            matches!(
                                p.kind,
                                ObjectKind::DocumentJournal
                                    | ObjectKind::BusinessProcess
                                    | ObjectKind::Task
                            )
                        })
                        .map(|p| {
                            (
                                p.object.as_str(),
                                db.object_rows.get(&p.object).map(Vec::len).unwrap_or(0),
                            )
                        })
                        .collect();
                    let object_rows_total: usize = object_rows.values().sum();
                    println!(
                        "db: catalog_items={} documents={} information_records={} periods={} movements={} constants={} enumeration_values={} catalog_tabular_rows={} document_tabular_rows={} plan_tabular_sections={} object_rows={}",
                        catalog_total,
                        document_total,
                        info_total,
                        period_total,
                        movement_total,
                        constant_total,
                        enumeration_values,
                        catalog_tabular_rows,
                        document_tabular_rows,
                        plan_tabular_sections,
                        object_rows_total
                    );
                    let accounting_entries: usize = db
                        .accounting_registers
                        .values()
                        .map(Vec::len)
                        .sum();
                    let calculation_records: usize = db
                        .calculation_registers
                        .values()
                        .map(Vec::len)
                        .sum();
                    let sequences: usize = db.sequences.values().map(Vec::len).sum();
                    let mapped_items: usize = db
                        .chart_of_accounts
                        .values()
                        .chain(db.chart_of_characteristic_types.values())
                        .chain(db.chart_of_calculation_types.values())
                        .chain(db.exchange_plans.values())
                        .chain(db.filter_criteria.values())
                        .map(Vec::len)
                        .sum();
                    let mapped_tabular_rows: usize = db
                        .chart_of_accounts
                        .values()
                        .chain(db.chart_of_characteristic_types.values())
                        .chain(db.chart_of_calculation_types.values())
                        .chain(db.exchange_plans.values())
                        .chain(db.filter_criteria.values())
                        .flat_map(|items| items.iter())
                        .map(|item| item.tabular.values().map(Vec::len).sum::<usize>())
                        .sum();
                    println!(
                        "db2: accounting_entries={} calculation_records={} sequences={} mapped_items={} mapped_tabular_rows={}",
                        accounting_entries,
                        calculation_records,
                        sequences,
                        mapped_items,
                        mapped_tabular_rows
                    );
                    if object_rows_total > 0 {
                        println!("  journal/process/task rows: {:?}", object_rows);
                    }
                    if let Some((enum_name, values)) = db
                        .enumerations
                        .iter()
                        .find(|(_, values)| !values.is_empty())
                    {
                        if let Some(Value::Ref(first)) = values.first() {
                            println!(
                                "  enum sample {}: {} values, first key {}",
                                enum_name,
                                values.len(),
                                first.key
                            );
                        }
                    }
                    catalogs.sort_by_key(|c| std::cmp::Reverse(c.0));
                    for (count, name) in catalogs.iter().take(10) {
                        println!("  {:>6} items  {}", count, name);
                    }
                    documents.sort_by_key(|d| std::cmp::Reverse(d.0));
                    for (count, name) in documents.iter() {
                        println!("  {:>6} docs   {}", count, name);
                    }
                    infos.sort_by_key(|i| std::cmp::Reverse(i.0));
                    for (count, name) in infos.iter().take(5) {
                        println!("  {:>6} infos  {}", count, name);
                    }
                    movements.sort_by_key(|m| std::cmp::Reverse(m.0));
                    for (count, name) in movements.iter().take(5) {
                        println!("  {:>6} moves  {}", count, name);
                    }
                    let raw = db.raw_tables();
                    let raw_prefixed = |kind: &str| -> usize {
                        raw.iter()
                            .filter(|(_, t)| t.kind == kind)
                            .map(|(_, t)| t.prefixes.iter().filter(|p| !p.is_empty()).count())
                            .sum()
                    };
                    println!(
                        "raw: tables_with_rows={} rows={} cells={} approx_bytes={} ({:.1} MB) top_level_prefixed_rows={} sub_table_prefixed_rows={}",
                        raw.len(),
                        raw.total_rows(),
                        raw.total_cells(),
                        raw.approx_bytes(),
                        raw.approx_bytes() as f64 / (1024.0 * 1024.0),
                        raw_prefixed("N"),
                        raw_prefixed("I"),
                    );
                    for table in raw.top_tables(10) {
                        println!(
                            "  {:>7} rows {:>3} cols {:>10} B  {:1} {:34} owner={}",
                            table.row_count(),
                            table.fields.len(),
                            table.approx_bytes(),
                            table.kind,
                            table.name,
                            if table.owner.is_empty() { "-" } else { table.owner.as_str() },
                        );
                    }
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            }
            println!("elapsed: {:.1}s", started.elapsed().as_secs_f64());
            return;
        }
        if folder == "plans" {
            let mut file = match File::open(path) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            };
            match load_dt_plans(&mut file) {
                Ok(plans) => {
                    let (config, schema, tables) =
                        (&plans.config, &plans.schema, &plans.tables);
                    let planned: HashSet<&str> =
                        tables.iter().map(|t| t.table.as_str()).collect();
                    let owner = |name: &str| {
                        tables
                            .iter()
                            .find(|t| t.table == name)
                            .map(|t| t.object.clone())
                            .unwrap_or_default()
                    };
                    let mut unplanned = 0usize;
                    for table in &schema.tables {
                        if !table.name.starts_with("Document") {
                            continue;
                        }
                        let planned_here = planned.contains(table.name.as_str());
                        if !planned_here {
                            unplanned += 1;
                        }
                        println!(
                            "{} {:14} {}",
                            if planned_here { "planned  " } else { "UNPLANNED" },
                            table.name,
                            owner(&table.name)
                        );
                    }
                    let planned_objects: HashSet<&str> =
                        tables.iter().map(|t| t.object.as_str()).collect();
                    let mut kind_stats: BTreeMap<String, (usize, usize)> = BTreeMap::new();
                    for o in &config.objects {
                        let entry = kind_stats.entry(format!("{:?}", o.kind)).or_default();
                        entry.0 += 1;
                        if planned_objects.contains(o.name.as_str()) {
                            entry.1 += 1;
                        }
                    }
                    println!(
                        "config_objects={} plans={} plan_tables={} unplanned={}",
                        config.objects.len(),
                        tables.len(),
                        planned.len(),
                        unplanned
                    );
                    println!("kinds (objects, planned): {:?}", kind_stats);
                    let missing: Vec<&str> = config
                        .objects
                        .iter()
                        .filter(|o| o.kind == ObjectKind::Document)
                        .map(|o| o.name.as_str())
                        .filter(|name| !planned_objects.contains(name))
                        .collect();
                    println!("document objects without a plan: {}", missing.len());
                    for name in missing {
                        println!("  {}", name);
                        match plans
                            .mappings
                            .iter()
                            .find(|m| m.kind == "Document" && m.name == name)
                        {
                            Some(m) => println!(
                                "    mapping: {} -> {} guid {} ({})",
                                m.canonical_name, m.table_name, m.object_guid, m.source_file
                            ),
                            None => println!("    mapping: none"),
                        }
                        match plans.config_guids.iter().find(|g| g.object_name == name) {
                            Some(g) => {
                                println!(
                                    "    config guid: {} (type {})",
                                    g.object_guid, g.type_guid
                                );
                                let db = plans.db_names.iter().find(|e| {
                                    e.guid.eq_ignore_ascii_case(&g.object_guid)
                                        && e.name.eq_ignore_ascii_case("Document")
                                });
                                match db {
                                    Some(e) => println!("    DBNames: {}{}", e.name, e.id),
                                    None => println!("    DBNames: none"),
                                }
                            }
                            None => println!("    config guid: none"),
                        }
                    }
                    let missing_regs: Vec<&remove_1c::meta::MetadataObject> = config
                        .objects
                        .iter()
                        .filter(|o| {
                            matches!(
                                o.kind,
                                ObjectKind::AccumulationRegister
                                    | ObjectKind::InformationRegister
                                    | ObjectKind::Constant
                            ) && !planned_objects.contains(o.name.as_str())
                        })
                        .collect();
                    println!(
                        "register/constant objects without a plan: {}",
                        missing_regs.len()
                    );
                    for o in missing_regs.iter() {
                        let prefix = match o.kind {
                            ObjectKind::InformationRegister => "InfoRg",
                            ObjectKind::AccumulationRegister => "AccumRg",
                            ObjectKind::Constant => "Const",
                            _ => "?",
                        };
                        let guids: Vec<&remove_1c::meta::loader::ConfigObjectGuid> = plans
                            .config_guids
                            .iter()
                            .filter(|g| g.object_name == o.name)
                            .collect();
                        let map = plans.mappings.iter().find(|m| m.name == o.name);
                        println!(
                            "  {:?} {} attrs={} mappings={} guids={}",
                            o.kind,
                            o.name,
                            o.attributes.len(),
                            map.is_some(),
                            guids.len()
                        );
                        for g in &guids {
                            let hit = plans.db_names.iter().find(|e| {
                                e.name.eq_ignore_ascii_case(prefix)
                                    && (e.guid.eq_ignore_ascii_case(&g.object_guid)
                                        || e.guid.eq_ignore_ascii_case(&g.type_guid)
                                        || e.guid.eq_ignore_ascii_case(&g.file_guid))
                            });
                            let any_hit: Vec<_> = plans
                                .db_names
                                .iter()
                                .filter(|e| {
                                    e.guid.eq_ignore_ascii_case(&g.object_guid)
                                        || e.guid.eq_ignore_ascii_case(&g.type_guid)
                                        || e.guid.eq_ignore_ascii_case(&g.file_guid)
                                })
                                .map(|e| (e.name.as_str(), e.id))
                                .collect();
                            println!(
                                "    guid obj={} type={} file={} dbname_hit={:?} any={:?}",
                                g.object_guid,
                                g.type_guid,
                                g.file_guid,
                                hit.map(|e| (e.id, e.guid.as_str())),
                                any_hit
                            );
                        }
                        if guids.is_empty() {
                            println!("    (no ConfigObjectGuid entry)");
                        }
                    }
                    println!(
                        "config_guids total={} names_not_in_config={}",
                        plans.config_guids.len(),
                        plans
                            .config_guids
                            .iter()
                            .filter(|g| config.object(&g.object_name).is_none())
                            .count()
                    );
                    let constant_names: Vec<&str> = config
                        .objects
                        .iter()
                        .filter(|o| o.kind == ObjectKind::Constant)
                        .map(|o| o.name.as_str())
                        .collect();
                    println!("config constants: {:?}", constant_names);
                    for plan in tables.iter().filter(|p| p.kind == ObjectKind::Constant) {
                        println!("  planned constant {} -> {}", plan.object, plan.table);
                    }
                    for prefix in ["InfoRg", "AccumRg", "Const", "DocumentJournal", "BPr", "BPrPoints"] {
                        let in_db: Vec<_> = plans
                            .db_names
                            .iter()
                            .filter(|e| e.name.starts_with(prefix))
                            .collect();
                        let mut db_kinds: BTreeMap<&str, usize> = BTreeMap::new();
                        for e in &in_db {
                            *db_kinds.entry(e.name.as_str()).or_default() += 1;
                        }
                        let in_schema: Vec<_> = schema
                            .tables
                            .iter()
                            .filter(|t| t.name.starts_with(prefix))
                            .collect();
                        let unplanned_schema: Vec<_> = in_schema
                            .iter()
                            .filter(|t| !planned.contains(t.name.as_str()))
                            .collect();
                        println!(
                            "prefix {} db_names={} kinds={:?} schema={} unplanned_schema={}",
                            prefix,
                            in_db.len(),
                            db_kinds,
                            in_schema.len(),
                            unplanned_schema.len()
                        );
                        for t in unplanned_schema.iter().take(6) {
                            let id = t.name.trim_start_matches(prefix);
                            let entries: Vec<_> = in_db
                                .iter()
                                .filter(|e| e.id.to_string() == id)
                                .collect();
                            println!(
                                "  unplanned schema {} fields={} dbmatches={:?}",
                                t.name,
                                t.fields.len(),
                                entries
                                    .iter()
                                    .map(|e| (e.name.as_str(), e.id, e.guid.as_str()))
                                    .collect::<Vec<_>>()
                            );
                            for e in &entries {
                                for g in &plans.config_guids {
                                    if g.object_guid.eq_ignore_ascii_case(&e.guid)
                                        || g.type_guid.eq_ignore_ascii_case(&e.guid)
                                        || g.file_guid.eq_ignore_ascii_case(&e.guid)
                                    {
                                        println!(
                                            "      matches config object {} obj={} type={} kind={:?} planned={}",
                                            g.object_name,
                                            g.object_guid,
                                            g.type_guid,
                                            config.object(&g.object_name).map(|o| format!("{:?}", o.kind)),
                                            planned_objects.contains(g.object_name.as_str())
                                        );
                                    }
                                }
                            }
                        }
                    }
                    // GUID formats: compare the DBNames entries of the tables
                    // that have no plan with the CONFIG object GUIDs above.
                    let unplanned_ids: HashSet<u32> = schema
                        .tables
                        .iter()
                        .filter(|t| {
                            t.name.starts_with("Document")
                                && t.name[8..].chars().all(|c| c.is_ascii_digit())
                                && !planned.contains(t.name.as_str())
                        })
                        .filter_map(|t| t.name[8..].parse().ok())
                        .collect();
                    println!("DBNames Document entries for unplanned tables:");
                    for e in plans.db_names.iter().filter(|e| {
                        e.name.eq_ignore_ascii_case("Document") && unplanned_ids.contains(&e.id)
                    }) {
                        println!("  {}{} guid {}", e.name, e.id, e.guid);
                    }
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            }
            return;
        }
        if folder == "rows" {
            let max_tables: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(12);
            let mut counts: Vec<usize> = Vec::new();
            let mut first: Vec<Option<Vec<Option<DtValue>>>> = Vec::new();
            let started = std::time::Instant::now();
            let result = DtReader::new(BufReader::new(file)).and_then(|reader| {
                reader.read_database(|index, row| {
                    if counts.len() <= index {
                        counts.resize(index + 1, 0);
                        first.resize(index + 1, None);
                    }
                    counts[index] += 1;
                    if first[index].is_none() {
                        first[index] = Some(row);
                    }
                    Ok(())
                })
            });
            let names = match result {
                Ok(names) => names,
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            };
            let total: usize = counts.iter().sum();
            let non_empty = counts.iter().filter(|c| **c > 0).count();
            println!(
                "database rows: tables={} non_empty={} rows={}",
                names.len(),
                non_empty,
                total
            );
            let mut order: Vec<usize> = (0..counts.len()).filter(|i| counts[*i] > 0).collect();
            order.sort_by_key(|i| std::cmp::Reverse(counts[*i]));
            for index in order.into_iter().take(max_tables) {
                let name = names.get(index).map(String::as_str).unwrap_or("?");
                println!(
                    "  {:>6} rows  {:32} {}",
                    counts[index],
                    name,
                    describe_row(first[index].as_ref())
                );
            }
            println!("elapsed: {:.1}s", started.elapsed().as_secs_f64());
            return;
        }
        match read_dt_folder(BufReader::new(file), folder) {
            Ok(entries) => {
                let total: usize = entries.iter().map(|e| e.data.len()).sum();
                println!("folder {}: rows={} bytes={}", folder, entries.len(), total);
                for entry in entries.iter().take(20) {
                    println!("  {:>10} {}", entry.data.len(), entry.name);
                }
                if entries.len() > 20 {
                    println!("  ... {} more", entries.len() - 20);
                }
            }
            Err(e) => {
                eprintln!("error: {}", e);
                std::process::exit(1);
            }
        }
        return;
    }

    let started = std::time::Instant::now();
    match load_configuration_from_dt(BufReader::new(file)) {
        Ok(config) => {
            println!(
                "configuration: name={:?} synonym={:?} version={} objects={}",
                config.name,
                config.synonym,
                config.version,
                config.objects.len()
            );
            let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
            for object in &config.objects {
                *by_kind.entry(format!("{:?}", object.kind)).or_default() += 1;
            }
            for (kind, count) in by_kind {
                println!("  {:28} {}", kind, count);
            }
            let with_forms = config
                .objects
                .iter()
                .filter(|o| !o.forms.is_empty())
                .count();
            let forms: usize = config.objects.iter().map(|o| o.forms.len()).sum();
            let attrs: usize = config.objects.iter().map(|o| o.attributes.len()).sum();
            let tabular: usize = config.objects.iter().map(|o| o.tabular_sections.len()).sum();
            println!(
                "  objects with forms={} forms={} attributes={} tabular_sections={}",
                with_forms, forms, attrs, tabular
            );
        }
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    }
    println!("elapsed: {:.1}s", started.elapsed().as_secs_f64());
}
