//! CLI smoke tool: load the demo infobase tables from a `1Cv8.1CD` file into
//! `core::Db` using the data-driven CONFIG/DBNames/DBSCHEMA mapping and print
//! catalogs/documents with tabular rows.
//!
//! Usage:
//!   load_demo <path-to-1Cv8.1CD>

use remove_1c::core::persist::load_from_cd1;
use remove_1c::core::Value;
use remove_1c::meta::ObjectKind;
use remove_1c::storage::Cd1File;
use std::path::Path;

fn show_value(v: &Value) -> String {
    match v {
        Value::Undefined => "Undefined".to_string(),
        other => other.to_1c_string(),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: load_demo <path-to-1Cv8.1CD>");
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
    let (config, db) = match load_from_cd1(&file) {
        Ok(loaded) => loaded,
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    };

    for object in &config.objects {
        match object.kind {
            ObjectKind::Catalog => {
                let items = db.catalog_items(&object.name);
                println!("Catalog {}: {} items", object.name, items.len());
                for item in items {
                    println!(
                        "  {} | {} | marked={}",
                        item.code, item.description, item.marked
                    );
                }
            }
            ObjectKind::Document => {
                let docs = db.documents(&object.name);
                println!("Documents {}: {} items", object.name, docs.len());
                for doc in docs {
                    println!(
                        "  {} | {} | posted={} | marked={}",
                        doc.number, doc.date, doc.posted, doc.marked
                    );
                    for ts in &object.tabular_sections {
                        let rows = doc.tabular_rows(&ts.name);
                        println!("    {}: {} rows", ts.name, rows.len());
                        for (i, row) in rows.iter().enumerate() {
                            let fields = ts
                                .attributes
                                .iter()
                                .map(|attr| {
                                    let value = row
                                        .get(&attr.name)
                                        .map(show_value)
                                        .unwrap_or_default();
                                    format!("{}={}", attr.name, value)
                                })
                                .collect::<Vec<_>>()
                                .join(" ");
                            println!("    line {}: {}", i + 1, fields);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
