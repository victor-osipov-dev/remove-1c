//! Print the `CONFIG` metadata bundle of a `1Cv8.1CD` file (read-only).
//!
//! Usage:
//!   cd1config <path-to-1Cv8.1CD>
//!
//! The output is the editable text bundle accepted by
//! `core::persist::save_configuration_to_copy`.

use remove_1c::core::persist::configuration_text_from_cd1;
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        eprintln!("usage: cd1config <path-to-1Cv8.1CD>");
        std::process::exit(2);
    }
    match configuration_text_from_cd1(Path::new(&args[1])) {
        Ok(text) => print!("{}", text),
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    }
}
