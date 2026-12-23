//! Running other programs. Arguments are passed one by one, never as a line
//! for a shell to take apart.

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Run a program and return what it prints.
pub fn run(program: &Path, args: &[&str]) -> Result<String> {
    let mut c = Command::new(program);
    c.args(args);
    output(c, program)
}

fn output(mut c: Command, program: &Path) -> Result<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let o = c
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("starting {}", program.display()))?;
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        let all = if err.trim().is_empty() { &out } else { &err };
        // VirtualBox prints progress and advice around the line that matters.
        let line = all
            .lines()
            .find(|l| l.to_lowercase().contains("error:"))
            .unwrap_or(all.trim());
        bail!("{}", line.trim());
    }
    Ok(out)
}

/// Run a fixed PowerShell script that ends in one hashtable, returned as JSON.
/// Values from the user go in as environment variables, so that nothing in
/// them can be taken for code. The script must not be built from input.
pub fn powershell(script: &'static str, values: &[(&str, &str)]) -> Result<Value> {
    ensure!(cfg!(windows), "this needs Windows");
    let exe = windows_folder().join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let full = format!(
        "$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue';\
         [Console]::OutputEncoding=New-Object Text.UTF8Encoding $false;\
         $r=try{{{script}\n}}catch{{@{{error=\"$($_.Exception.Message)\"}}}};\
         ConvertTo-Json -InputObject $r -Compress -Depth 5"
    );
    let mut c = Command::new(&exe);
    c.args(["-NoProfile", "-NonInteractive", "-Command", &full]);
    // Set by newer PowerShell versions to modules this one cannot load.
    c.env_remove("PSModulePath");
    for (k, v) in values {
        c.env(k, v);
    }
    let out = output(c, &exe)?;
    let v: Value = serde_json::from_str(out.trim_start_matches('\u{feff}').trim())
        .with_context(|| format!("PowerShell answered: {}", out.trim()))?;
    if let Some(e) = v["error"].as_str() {
        bail!("{}", e.trim());
    }
    Ok(v)
}

pub fn windows_folder() -> PathBuf {
    std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), PathBuf::from)
}

/// The first of these that exists: full paths, or names looked up in PATH.
/// The current folder is never searched.
pub fn find(places: &[PathBuf], name: &str) -> Option<PathBuf> {
    if let Some(p) = places.iter().find(|p| p.is_file()) {
        return Some(p.clone());
    }
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(&name))
        .find(|p| p.is_file())
}

/// `C:\Program Files` and its 32-bit twin.
pub fn program_folders() -> Vec<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]
        .iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect()
}

/// Show an argument in a command that the user can copy.
pub fn quoted(s: &str) -> String {
    if cfg!(windows) {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The same for PowerShell, which takes curly quotes for quotes as well.
pub fn ps_quoted(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        out.push(c);
        if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(ps_quoted("it's"), "'it''s'");
        assert_eq!(ps_quoted("a\u{2019}b"), "'a\u{2019}\u{2019}b'");
    }

    #[cfg(windows)]
    #[test]
    fn values_are_not_code() {
        let nasty = "x'; $(throw 'no') \"; Remove-Item * #\u{e9}";
        let v = powershell("@{back=$env:DW_X;list=@()}", &[("DW_X", nasty)]).unwrap();
        assert_eq!(v["back"], nasty);
        assert_eq!(v["list"].as_array().map(Vec::len), Some(0));
        let e = powershell("throw \"bad $env:DW_X\"", &[("DW_X", nasty)]).unwrap_err();
        assert!(e.to_string().starts_with("bad x'"));
    }
}
