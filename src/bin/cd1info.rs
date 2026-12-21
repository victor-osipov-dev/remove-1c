//! CLI inspector for `1Cv8.1CD` files (storage layer smoke tool).
//!
//! Usage:
//!   cd1info <path-to-1Cv8.1CD>                 summary: header + tables
//!   cd1info <path-to-1Cv8.1CD> <table> [rows]  table fields + first rows (default 3)

use remove_1c::storage::{Cd1File, Cd1Value};
use std::path::Path;

fn show_value(v: &Cd1Value) -> String {
    match v {
        Cd1Value::Null => "<null>".into(),
        Cd1Value::Bool(b) => b.to_string(),
        Cd1Value::Number(n) => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        Cd1Value::Text(s) => format!("{:?}", s),
        Cd1Value::Binary(b) => {
            let hex: String = b.iter().take(16).map(|x| format!("{:02X}", x)).collect();
            format!("0x{}", hex)
        }
        Cd1Value::DateTime(d) => d.to_string(),
        Cd1Value::Version(v) => format!("ver({})", v),
        Cd1Value::Blob(b) => format!("blob(off={},size={},text={})", b.chunk, b.size, b.text),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: cd1info <path-to-1Cv8.1CD> [table] [rows]");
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
    if args.len() >= 3 {
        let table_name = &args[2];
        let max_rows: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(3);
        let table = match file.table(table_name) {
            Some(t) => t,
            None => {
                eprintln!("error: table {} not found", table_name);
                std::process::exit(1);
            }
        };
        println!(
            "table {}: row_length={} data_page={} blob_page={} index_page={}",
            table.name, table.row_length, table.data_page, table.blob_page, table.index_page
        );
        println!("fields ({}):", table.fields.len());
        for f in &table.fields {
            println!(
                "  {:24} {:5} offset={:<3} len={:<3} null={} prec={}",
                f.name,
                match f.ftype {
                    remove_1c::storage::cd1::FieldType::Binary => "B",
                    remove_1c::storage::cd1::FieldType::Bool => "L",
                    remove_1c::storage::cd1::FieldType::Numeric => "N",
                    remove_1c::storage::cd1::FieldType::TextFixed => "NC",
                    remove_1c::storage::cd1::FieldType::TextVar => "NVC",
                    remove_1c::storage::cd1::FieldType::Version => "RV",
                    remove_1c::storage::cd1::FieldType::Number64 => "NT",
                    remove_1c::storage::cd1::FieldType::Integer64 => "I",
                    remove_1c::storage::cd1::FieldType::DateTime => "DT",
                },
                f.data_offset,
                f.data_length,
                f.null_exists,
                f.precision
            );
        }
        match file.table_rows(table) {
            Ok(rows) => {
                let non_empty: Vec<_> = rows.iter().filter(|r| !r.is_empty()).collect();
                println!("rows: total={} non_empty={}", rows.len(), non_empty.len());
                for (i, r) in non_empty.iter().take(max_rows).enumerate() {
                    println!("--- row {} ---", i);
                    for f in &table.fields {
                        match file.value(table, r, &f.name) {
                            Ok(Cd1Value::Blob(b)) => {
                                if b.size == 0 {
                                    println!("  {:24} = <blob empty>", f.name);
                                } else {
                                    let data = file.read_blob_data(table.blob_page, b.chunk, b.size);
                                    match data {
                                        Ok(bytes) => {
                                            let preview = if b.text {
                                                let units: Vec<u16> = bytes
                                                    .chunks_exact(2)
                                                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                                                    .collect();
                                                let s = String::from_utf16_lossy(&units);
                                                format!("{:?}", s.chars().take(120).collect::<String>())
                                            } else {
                                                let hex: String = bytes.iter().take(24).map(|x| format!("{:02X}", x)).collect();
                                                format!("0x{}...", hex)
                                            };
                                            println!(
                                                "  {:24} = blob(off={},size={}) {}",
                                                f.name, b.chunk, b.size, preview
                                            );
                                        }
                                        Err(e) => println!("  {:24} = <blob error {}>", f.name, e),
                                    }
                                }
                            }
                            Ok(v) => println!("  {:24} = {}", f.name, show_value(&v)),
                            Err(e) => println!("  {:24} = <error {}>", f.name, e),
                        }
                    }
                }
            }
            Err(e) => eprintln!("error reading rows: {}", e),
        }
        return;
    }
    println!(
        "1CD {} version={} pages={} page_size={} locale={} tables={}",
        path.display(),
        file.version_string(),
        file.total_pages,
        file.page_size,
        file.locale,
        file.tables.len()
    );
    for t in &file.tables {
        let rows = file.table_rows(t).map(|r| r.len()).unwrap_or(0);
        let non_empty = file
            .table_rows(t)
            .map(|r| r.iter().filter(|x| !x.is_empty()).count())
            .unwrap_or(0);
        println!(
            "  {:36} fields={:<3} row_len={:<4} rows={:<6} used={}",
            t.name,
            t.fields.len(),
            t.row_length,
            rows,
            non_empty
        );
    }
}
