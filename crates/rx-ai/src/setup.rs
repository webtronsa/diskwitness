//! Fetching the engine (llama.cpp, MIT) and the model (Gemma 4 E2B,
//! Apache-2.0). Both are fixed versions, checked against SHA-256 values
//! written here before they are used. This is the only time the AI helper
//! goes online, and only when the user asks for it.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub struct Part {
    pub name: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

pub const MODEL: Part = Part {
    name: "gemma-4-E2B_q4_0-it.gguf",
    url: "https://huggingface.co/google/gemma-4-E2B-it-qat-q4_0-gguf/resolve/675cff42a74c774d6cb76f76d8eacb49b48c9b93/gemma-4-E2B_q4_0-it.gguf",
    size: 3_349_516_256,
    sha256: "fa401b55b07ee70a54c6dae3903c783a6e65064312529ea57175cb5f8dec6634",
};

macro_rules! engine {
    ($file:literal, $size:literal, $sha:literal) => {
        Some(Part {
            name: $file,
            url: concat!(
                "https://github.com/ggml-org/llama.cpp/releases/download/b13604/",
                $file
            ),
            size: $size,
            sha256: $sha,
        })
    };
}

/// The engine for this computer. There is none for Intel Macs.
pub fn engine() -> Option<Part> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => engine!(
            "llama-b13604-bin-win-cpu-x64.zip",
            27_749_871,
            "93bcd6979ef190fe4b42358e9bb2fdd2f46a9472ca67c5bf060ec00e883bd51c"
        ),
        ("windows", "aarch64") => engine!(
            "llama-b13604-bin-win-cpu-arm64.zip",
            15_572_953,
            "50a58efd9794bac842a9c8317d9e7de5c73d7175692f88ce8a902b4b6d6acb79"
        ),
        ("macos", "aarch64") => engine!(
            "llama-b13604-bin-macos-arm64.tar.gz",
            17_895_688,
            "6f1b5a131eb41899f116b56f26fb7d41853b9eafc8d960d6f9e5231b8c109b9a"
        ),
        ("linux", "x86_64") => engine!(
            "llama-b13604-bin-ubuntu-x64.tar.gz",
            24_796_188,
            "67a0d80fd05b0deaaf26825eeae23508dc96aef8083047dd6e8029b0a859fd49"
        ),
        ("linux", "aarch64") => engine!(
            "llama-b13604-bin-ubuntu-arm64.tar.gz",
            20_220_051,
            "caa9179d780f9f4fd2929691932b6db68e987056422945ebb2b7d4d2bf343b5a"
        ),
        _ => None,
    }
}

/// Where DiskWitness keeps its own settings for this user.
fn home() -> Option<PathBuf> {
    let var = |n: &str| {
        std::env::var_os(n)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = match std::env::consts::OS {
        "windows" => var("LOCALAPPDATA")?,
        "macos" => var("HOME")?.join("Library/Application Support"),
        _ => var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local/share")))?,
    };
    Some(base.join("za.co.openresilience.diskwitness"))
}

/// The folder the AI helper is in, or would be put in by default. A choice
/// made earlier is remembered.
pub fn folder() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("DISKWITNESS_AI_DIR") {
        return Ok(d.into());
    }
    let home = home().context("this computer has no folder for app data")?;
    Ok(match std::fs::read_to_string(home.join("ai-folder.txt")) {
        Ok(s) if !s.trim().is_empty() => s.trim().into(),
        _ => home.join("ai"),
    })
}

fn remember(dir: &Path) -> Result<()> {
    if std::env::var_os("DISKWITNESS_AI_DIR").is_some() {
        return Ok(());
    }
    let home = home().context("this computer has no folder for app data")?;
    std::fs::create_dir_all(&home)?;
    std::fs::write(
        home.join("ai-folder.txt"),
        dir.to_str().context("unusual folder name")?,
    )?;
    Ok(())
}

pub(crate) fn server(dir: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    };
    walkdir::WalkDir::new(dir.join(engine()?.sha256.get(..12)?))
        .max_depth(4)
        .into_iter()
        .filter_map(Result::ok)
        .find(|e| e.file_name() == name)
        .map(|e| e.into_path())
}

/// Both parts are there. They only get their final names once checked.
pub fn ready(dir: &Path) -> bool {
    let model = std::fs::metadata(dir.join(MODEL.name)).is_ok_and(|m| m.len() == MODEL.size);
    model && server(dir).is_some()
}

/// Windows' own copy of a tool, so that nothing else on the path is run.
fn system(tool: &str) -> PathBuf {
    match std::env::var_os("SystemRoot") {
        Some(r) if cfg!(windows) => Path::new(&r).join("System32").join(format!("{tool}.exe")),
        _ => tool.into(),
    }
}

pub(crate) fn quiet(mut c: Command) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // no console window
    }
    c.stdin(Stdio::null());
    c
}

fn sha256(path: &Path, tick: &mut dyn FnMut(u64) -> bool) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let (mut h, mut b, mut done) = (Sha256::new(), vec![0; 1 << 20], 0);
    loop {
        let n = f.read(&mut b)?;
        if n == 0 {
            return Ok(hex::encode(h.finalize()));
        }
        h.update(&b[..n]);
        done += n as u64;
        if !tick(done) {
            bail!("stopped");
        }
    }
}

type Tick<'a> = &'a mut dyn FnMut(&str, u64, u64) -> bool;

/// Download one part, carrying on from where an earlier attempt stopped.
fn fetch(p: &Part, dir: &Path, tick: Tick) -> Result<PathBuf> {
    let part = dir.join(format!("{}.part", p.name));
    let have = || std::fs::metadata(&part).map_or(0, |m| m.len());
    if have() > p.size {
        std::fs::remove_file(&part)?;
    }
    if have() < p.size {
        let mut c = quiet(Command::new(system("curl")));
        c.args(["--fail", "--location", "--silent", "--show-error"])
            .args(["--proto", "=https", "--proto-redir", "=https"])
            .args(["--retry", "5", "--connect-timeout", "30"])
            .args(["--continue-at", "-", "--user-agent", "DiskWitness"])
            .arg("--output")
            .arg(&part)
            .arg(p.url)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = c.spawn().context("starting the download")?;
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break s;
            }
            if !tick("Downloading", have(), p.size) {
                let _ = child.kill();
                let _ = child.wait();
                bail!("stopped");
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        if !status.success() {
            let mut e = String::new();
            if let Some(mut s) = child.stderr.take() {
                let _ = s.read_to_string(&mut e);
            }
            match status.code() {
                Some(23) => bail!("could not save the download: is the drive full?"),
                _ => bail!("the download failed: {}", e.trim()),
            }
        }
    }
    let got = sha256(&part, &mut |n| tick("Checking", n, p.size))?;
    if got != p.sha256 {
        std::fs::remove_file(&part)?;
        bail!("the download was damaged or changed, so it was thrown away; try again");
    }
    Ok(part)
}

/// Download, check and unpack whatever is missing. `tick` gets (stage, done,
/// total) and returns false to stop; the next attempt carries on from there.
pub fn install(dir: &Path, mut tick: impl FnMut(&str, u64, u64) -> bool) -> Result<()> {
    let Some(engine) = engine() else {
        bail!("the AI helper does not work on this kind of computer yet");
    };
    std::fs::create_dir_all(dir)?;
    if server(dir).is_none() {
        let part = fetch(&engine, dir, &mut tick)?;
        let tmp = dir.join("unpacking");
        std::fs::create_dir_all(&tmp)?;
        let mut c = quiet(Command::new(system("tar")));
        let out = c.arg("-xf").arg(&part).arg("-C").arg(&tmp).output()?;
        if !out.status.success() {
            bail!("unpacking failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        std::fs::rename(&tmp, dir.join(&engine.sha256[..12]))?;
        std::fs::remove_file(&part)?;
    }
    if !ready(dir) {
        let part = fetch(&MODEL, dir, &mut tick)?;
        std::fs::rename(part, dir.join(MODEL.name))?;
    }
    if !ready(dir) {
        bail!("the engine was unpacked but could not be found");
    }
    remember(dir)
}

/// Bytes `install` still has to fetch.
pub fn missing(dir: &Path) -> u64 {
    let left = |p: &Part| {
        let part = dir.join(format!("{}.part", p.name));
        p.size - std::fs::metadata(part).map_or(0, |m| m.len().min(p.size))
    };
    let e = match engine() {
        Some(e) if server(dir).is_none() => left(&e),
        _ => 0,
    };
    let have = std::fs::metadata(dir.join(MODEL.name)).is_ok_and(|m| m.len() == MODEL.size);
    e + if have { 0 } else { left(&MODEL) }
}
