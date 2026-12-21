//! CLI write-back check: edit one document field in a copy of an infobase.
//!
//! Usage:
//!   cd1write <source.1CD> <target.1CD> <document> <number> <field> <value>
//!
//! `field` is one of `date`, `number`, `posted`, `marked`; `value` is the new
//! field text (`true`/`false` for the flags). The source file is only read:
//! the result is written to `target` and then re-opened to show what the
//! loader sees after the save.

use remove_1c::core::persist::{load_from_cd1, save_database_copy};
use remove_1c::storage::Cd1File;
use std::path::Path;

fn parse_bool(s: &str) -> Result<bool, String> {
    match s.to_lowercase().as_str() {
        "true" | "1" | "да" => Ok(true),
        "false" | "0" | "нет" => Ok(false),
        other => Err(format!("expected true/false, got {:?}", other)),
    }
}

fn run(args: &[String]) -> Result<(), String> {
    if args.len() != 7 {
        return Err(
            "usage: cd1write <source.1CD> <target.1CD> <document> <number> <field> <value>"
                .to_string(),
        );
    }
    let source = Path::new(&args[1]);
    let target = Path::new(&args[2]);
    let doc_type = &args[3];
    let number = &args[4];
    let field = args[5].to_lowercase();
    let value = &args[6];

    let file = Cd1File::open(source).map_err(|e| e.to_string())?;
    let (_config, mut db) = load_from_cd1(&file).map_err(|e| e.to_string())?;
    {
        let doc = db
            .document_mut(doc_type, number)
            .ok_or_else(|| format!("document {}.{} not found", doc_type, number))?;
        match field.as_str() {
            "date" => doc.date = value.clone(),
            "number" => doc.number = value.clone(),
            "posted" => doc.posted = parse_bool(value)?,
            "marked" => doc.marked = parse_bool(value)?,
            other => {
                return Err(format!(
                    "unknown field {:?}; expected date, number, posted or marked",
                    other
                ))
            }
        }
    }
    save_database_copy(&db, source, target).map_err(|e| e.to_string())?;

    let saved = Cd1File::open(target).map_err(|e| e.to_string())?;
    let (_config, db2) = load_from_cd1(&saved).map_err(|e| e.to_string())?;
    println!(
        "saved {} into {} ({} pages)",
        doc_type,
        target.display(),
        saved.total_pages
    );
    for doc in db2.documents(doc_type) {
        println!(
            "  {}.{} от {} проведён={} помечен={} строк={}",
            doc_type,
            doc.number,
            doc.date,
            doc.posted,
            doc.marked,
            doc.tabular.values().map(|v| v.len()).sum::<usize>()
        );
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Err(e) = run(&args) {
        eprintln!("error: {}", e);
        std::process::exit(1);
    }
}
