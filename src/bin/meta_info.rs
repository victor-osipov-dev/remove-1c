//! CLI inspector for the metadata first slice of a `1Cv8.1CD` file.
//!
//! Usage: `meta_info <path-to-1Cv8.1CD>`

use remove_1c::meta::forms::load_form_layouts;
use remove_1c::meta::loader::{
    inspect_database, load_configuration, ParamPayload, SchemaTable, V8Value,
};
use remove_1c::meta::TypeDef;
use remove_1c::storage::Cd1File;
use std::path::Path;

fn describe_v8(v: &V8Value) -> String {
    match v {
        V8Value::List(items) => format!("V8 list[{}]", items.len()),
        V8Value::Str(s) => format!("V8 str[{}]", s.chars().count()),
        V8Value::Num(n) => format!("V8 num({})", n),
        V8Value::Bool(b) => format!("V8 bool({})", b),
        V8Value::Atom(a) => {
            if a.starts_with("#base64:") {
                format!("V8 atom(#base64, {} chars)", a.len() - "#base64:".len())
            } else {
                format!("V8 atom({})", a)
            }
        }
    }
}

fn describe_type(t: &remove_1c::meta::loader::SchemaType) -> String {
    let mut s = format!("{}", t.code);
    if t.length > 0 {
        s.push_str(&t.length.to_string());
    }
    if t.precision > 0 {
        s.push('.');
        s.push_str(&t.precision.to_string());
    }
    if !t.ref_table.is_empty() {
        s.push_str(&format!("({},{})", t.ref_table, t.ref_kind));
    }
    s
}

fn describe_typedef(ty: &TypeDef) -> String {
    match ty {
        TypeDef::String { length } => format!("String({})", length),
        TypeDef::Number { length, precision } => format!("Number({},{})", length, precision),
        TypeDef::Date | TypeDef::DateOnly => "Date".to_string(),
        TypeDef::Boolean => "Boolean".to_string(),
        TypeDef::Ref { object } => format!("Ref({})", object),
        TypeDef::Any => "Any".to_string(),
    }
}

fn describe_table_fields(table: &SchemaTable) -> String {
    table
        .fields
        .iter()
        .map(|f| {
            let types = f
                .types
                .iter()
                .map(describe_type)
                .collect::<Vec<_>>()
                .join("|");
            if f.nullable {
                format!("{}:{}(nullable)", f.name, types)
            } else {
                format!("{}:{}", f.name, types)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: meta_info <path-to-1Cv8.1CD>");
        std::process::exit(2);
    }
    let path = Path::new(&args[1]);
    let file = match Cd1File::open(path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    };
    let info = match inspect_database(&file) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    };

    println!(
        "1CD {} version={} pages={} page_size={} locale={}",
        path.display(),
        info.version,
        info.total_pages,
        info.page_size,
        info.locale
    );
    let non_empty_tables = info
        .tables
        .iter()
        .filter(|t| t.used_rows > 0)
        .count();
    println!(
        "physical tables: {} (with rows: {})",
        info.tables.len(),
        non_empty_tables
    );

    let mut all_schema = Vec::new();
    info.schema.all_tables(&mut all_schema);
    let subtables = all_schema.len().saturating_sub(info.schema.tables.len());
    println!(
        "schema: version={} top_level_tables={} subtables={} total_schema_tables={} resolved_physical={}",
        info.schema.version,
        info.schema.tables.len(),
        subtables,
        all_schema.len(),
        info.objects.len()
    );

    println!("objects with rows ({}):", info.objects.iter().filter(|o| o.used_rows > 0).count());
    for obj in info.objects.iter().filter(|o| o.used_rows > 0) {
        println!(
            "  {} -> {} [kind={} id={}] used={}/{} fields={} indexes={}",
            obj.schema_table,
            obj.physical_table,
            obj.table_kind,
            obj.table_id,
            obj.used_rows,
            obj.total_rows,
            obj.fields.len(),
            obj.indexes.len()
        );
    }

    // Show details for schema tables that actually contain rows (the real configuration data).
    println!("schema details for non-empty tables:");
    for table in &info.schema.tables {
        let physical = table.physical_name();
        let Some(obj) = info
            .objects
            .iter()
            .find(|o| o.physical_table.eq_ignore_ascii_case(&physical))
        else {
            continue;
        };
        if obj.used_rows == 0 {
            continue;
        }
        println!(
            "  {} ({}, {}): fields [{}]",
            obj.physical_table,
            obj.schema_table,
            table.category,
            describe_table_fields(table)
        );
        if !table.indexes.is_empty() {
            let idx = table
                .indexes
                .iter()
                .map(|ix| {
                    format!(
                        "{}{}({})",
                        ix.name,
                        if ix.unique { "!" } else { "" },
                        ix.fields.join(",")
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            println!("    indexes: {}", idx);
        }
        for sub in &table.sub_tables {
            if let Some(sub_obj) = info.objects.iter().find(|o| {
                o.physical_table
                    .eq_ignore_ascii_case(&sub.physical_name())
            }) {
                if sub_obj.used_rows > 0 {
                    println!(
                        "    subtable {} ({}, {}): fields [{}]",
                        sub_obj.physical_table,
                        sub_obj.schema_table,
                        sub.category,
                        describe_table_fields(sub)
                    );
                }
            }
        }
    }

    let zero_guid = "00000000-0000-0000-0000-000000000000";
    let mapped_names: Vec<_> = info
        .db_names
        .iter()
        .filter(|e| e.guid != zero_guid)
        .collect();
    println!(
        "db names (DBNames): total={} with_object_guid={}",
        info.db_names.len(),
        mapped_names.len()
    );
    for entry in mapped_names {
        println!(
            "  id={:<3} name={:<10} guid={}",
            entry.id, entry.name, entry.guid
        );
    }

    println!("name mappings (.si): {}", info.name_mappings.len());
    for mapping in &info.name_mappings {
        println!(
            "  {} [{}] -> {} (id {}) object={} type={} source={}",
            mapping.canonical_name,
            mapping.display_name,
            mapping.table_name,
            mapping.table_id,
            mapping.object_guid,
            mapping.type_guid,
            mapping.source_file
        );
    }

    match load_configuration(&file) {
        Ok(config) => {
            println!(
                "configuration: name={:?} synonym={:?} version={} objects={}",
                config.name,
                config.synonym,
                config.version,
                config.objects.len()
            );
            for object in &config.objects {
                let form_names = object
                    .forms
                    .iter()
                    .map(|f| format!("{}:{:?}", f.name, f.kind))
                    .collect::<Vec<_>>()
                    .join(", ");
                println!(
                    "  {:?} {} (synonym={:?}) attrs={} tabular_sections={} forms=[{}]",
                    object.kind,
                    object.name,
                    object.synonym,
                    object.attributes.len(),
                    object.tabular_sections.len(),
                    form_names
                );
                for attr in &object.attributes {
                    println!(
                        "    attr {} (synonym={:?}): {} required={}",
                        attr.name,
                        attr.synonym,
                        describe_typedef(&attr.ty),
                        attr.required
                    );
                }
                for ts in &object.tabular_sections {
                    println!(
                        "    tabular {} (synonym={:?}) attrs={}",
                        ts.name,
                        ts.synonym,
                        ts.attributes.len()
                    );
                    for attr in &ts.attributes {
                        println!(
                            "      attr {} (synonym={:?}): {} required={}",
                            attr.name,
                            attr.synonym,
                            describe_typedef(&attr.ty),
                            attr.required
                        );
                    }
                }
            }
            match load_form_layouts(&file, &config) {
                Ok(layouts) => {
                    println!("form layouts: {}", layouts.len());
                    for layout in &layouts {
                        let attrs = layout
                            .attributes
                            .iter()
                            .map(|a| {
                                format!(
                                    "{}(main={},ty={})",
                                    a.name,
                                    a.main,
                                    a.ty_hint.as_deref().unwrap_or("-")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        println!(
                            "  {} [object={} kind={:?} title={:?}] attrs=[{}] elements={} commands={} events={} module_chars={}",
                            layout.name,
                            layout.object,
                            layout.kind,
                            layout.title,
                            attrs,
                            layout.elements.len(),
                            layout.commands.len(),
                            layout.events.len(),
                            layout.module.chars().count()
                        );
                        for el in layout.elements.iter().take(6) {
                            println!(
                                "    element {} kind={:?} parent={:?} data_path={:?} xywh=({:?},{:?},{:?},{:?})",
                                el.name,
                                el.kind,
                                el.parent,
                                el.data_path,
                                el.x,
                                el.y,
                                el.w,
                                el.h
                            );
                        }
                        if layout.elements.len() > 6 {
                            println!(
                                "    ... {} more elements",
                                layout.elements.len() - 6
                            );
                        }
                        for cmd in &layout.commands {
                            println!(
                                "    command {} title={:?} action={:?} visible={:?}",
                                cmd.name, cmd.title, cmd.action, cmd.visible
                            );
                        }
                        for ev in &layout.events {
                            println!("    event {} handler={}", ev.name, ev.handler);
                        }
                    }
                }
                Err(e) => println!("form layouts: error: {}", e),
            }
        }
        Err(e) => println!("configuration: error: {}", e),
    }

    let mut v8_count = 0usize;
    let mut text_count = 0usize;
    let mut binary_count = 0usize;
    for p in &info.params {
        match &p.payload {
            ParamPayload::V8(_) => v8_count += 1,
            ParamPayload::Text(_) => text_count += 1,
            ParamPayload::Binary { .. } => binary_count += 1,
        }
    }
    println!(
        "params: total={} inflated_v8={} plain_text={} binary_undecoded={}",
        info.params.len(),
        v8_count,
        text_count,
        binary_count
    );
    for p in &info.params {
        let payload = match &p.payload {
            ParamPayload::V8(v) => describe_v8(v),
            ParamPayload::Text(s) => format!("text[{} chars]", s.chars().count()),
            ParamPayload::Binary { bytes } => {
                format!("binary[{} bytes; inflate failed]", bytes)
            }
        };
        println!(
            "  {:48} datasize={:<6} payload={}",
            p.filename, p.data_size, payload
        );
    }
}
