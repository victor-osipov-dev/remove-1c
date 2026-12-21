//! Minimal Windows COM automation bridge.
//!
//! COM objects (including the installed 1C `V83.COMConnector`) are driven
//! through Windows PowerShell's `New-Object -ComObject`, using the 32-bit
//! PowerShell when available (the 64-bit 1C COM class is often registered only
//! in the 32-bit hive). Scripts are written as UTF-8 with BOM so Cyrillic
//! identifiers survive Windows PowerShell 5.1.

use std::sync::atomic::{AtomicUsize, Ordering};

/// Path to the PowerShell executable used for COM automation.
#[cfg(windows)]
pub fn powershell_path() -> String {
    let wow = std::env::var("WINDIR")
        .map(|w| format!("{}\\SysWOW64\\WindowsPowerShell\\v1.0\\powershell.exe", w))
        .unwrap_or_else(|_| {
            "C:\\Windows\\SysWOW64\\WindowsPowerShell\\v1.0\\powershell.exe".to_string()
        });
    if std::path::Path::new(&wow).exists() {
        wow
    } else {
        "powershell.exe".to_string()
    }
}

/// Runs a PowerShell script that uses COM and returns its trimmed UTF-8 stdout.
#[cfg(windows)]
pub fn run_com_script(script: &str) -> Result<String, String> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "remove1c_com_{}_{}.ps1",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut bytes = Vec::with_capacity(script.len() + 3);
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(script.as_bytes());
    std::fs::write(&path, bytes).map_err(|e| format!("write COM script: {}", e))?;
    let output = std::process::Command::new(powershell_path())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&path)
        .output();
    let _ = std::fs::remove_file(&path);
    let output = output.map_err(|e| format!("run PowerShell COM script: {}", e))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stdout.is_empty() {
            format!("PowerShell COM script failed ({}): {}", output.status, stderr)
        } else {
            format!("PowerShell COM script failed ({}): {}", output.status, stdout)
        });
    }
    Ok(stdout)
}

#[cfg(not(windows))]
pub fn run_com_script(_script: &str) -> Result<String, String> {
    Err("COM automation is only available on Windows".to_string())
}

/// Instantiates a COM object by ProgID (`New-Object -ComObject`), returning the
/// PowerShell line describing its type on success.
pub fn create_com_object(prog_id: &str) -> Result<String, String> {
    let escaped = prog_id.replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference='Stop'\r\n[Console]::OutputEncoding=[Text.Encoding]::UTF8\r\n$o = New-Object -ComObject '{escaped}'\r\nWrite-Output 'OK'\r\n"
    );
    run_com_script(&script)
}

/// Connects `V83.COMConnector` to a 1C infobase and checks that a Query object
/// can be created. Returns `OK` on success.
pub fn connect_1c_file_base(connection: &str, query: &str) -> Result<String, String> {
    let escaped_connection = connection.replace('\'', "''");
    let escaped_query = query.replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference='Stop'\r\n[Console]::OutputEncoding=[Text.Encoding]::UTF8\r\n$c = New-Object -ComObject 'V83.COMConnector'\r\n$b = $c.Connect('{escaped_connection}')\r\nif ($null -eq $b) {{ throw 'COMConnector.Connect returned null' }}\r\n$q = $b.NewObject('Query')\r\n$q.Text = '{escaped_query}'\r\n$sel = $q.Execute().Select()\r\n$rows = 0\r\nwhile ($sel.Next()) {{ $rows++ }}\r\nWrite-Output ('OK:' + $rows)\r\n"
    );
    run_com_script(&script)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn com_bridge_roundtrip_with_scripting_dictionary() {
        let script = "$d = New-Object -ComObject Scripting.Dictionary\n$d.Add('a', 1)\n$d.Add('b', 2)\nWrite-Output ($d.Count.ToString() + ':' + $d.Item('b'))\n";
        let out = run_com_script(script).expect("COM roundtrip");
        assert_eq!(out, "2:2");
    }

    #[cfg(windows)]
    #[test]
    fn com_bridge_creates_installed_v83_connector() {
        if !std::path::Path::new(
            "C:\\Program Files (x86)\\1cv8",
        )
        .exists()
            && !std::path::Path::new("C:\\Program Files\\1cv8").exists()
        {
            return;
        }
        let out = create_com_object("V83.COMConnector").expect("V83.COMConnector COM object");
        assert!(!out.is_empty());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a registered 1C COMConnector typelib and a local file infobase"]
    fn com_connector_queries_local_base() {
        let connection = r#"File="C:\Users\victor\Documents\1C\AccountingEduc";Usr="";Pwd="";"#;
        let out = connect_1c_file_base(connection, "ВЫБРАТЬ ПЕРВЫЕ 1 Ссылка ИЗ Справочник.Валюты")
            .expect("1C COM query");
        assert!(out.starts_with("OK:"));
    }
}
