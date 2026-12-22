//! What people did on a computer, from the traces Windows and browsers keep:
//! browser history and downloads, USB drives, programs run, files opened, and
//! where and with what photos were taken. Deleted copies are read too.
//!
//! Every item names the file it came from, so it can be checked by hand.

mod exif;
mod registry;
mod sqlite;

use anyhow::{bail, Result};
use registry::{u16_at, u32_at, u64_at, utf16z, Hive, Key};
use rx_media::FileSource;
use serde::Serialize;
use sqlite::Db;
use std::io::{self, Read, Write};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Web,
    Download,
    Usb,
    Program,
    File,
    Photo,
    System,
}

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::Web,
        Kind::Download,
        Kind::Usb,
        Kind::Program,
        Kind::File,
        Kind::Photo,
        Kind::System,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Kind::Web => "web",
            Kind::Download => "download",
            Kind::Usb => "usb",
            Kind::Program => "program",
            Kind::File => "file",
            Kind::Photo => "photo",
            Kind::System => "system",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub kind: Kind,
    /// Unix seconds, UTC. `None` when the trace has no time of its own.
    pub time: Option<i64>,
    /// Account the trace belongs to, from its path.
    pub user: String,
    pub what: String,
    pub detail: String,
    /// The file it was read from.
    pub source: String,
    /// That file was deleted, so parts of it may be damaged.
    pub deleted: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct Found {
    pub items: Vec<Item>,
    /// Traces that could not be read, and why.
    pub failed: Vec<String>,
    pub cancelled: bool,
}

const MAX_FILE: u64 = 512 << 20;
const PHOTO_HEAD: usize = 1 << 20;

/// What a file is worth reading for, judged by its path.
#[derive(Clone, Copy, PartialEq)]
enum Trace {
    Browser,
    System,
    Software,
    User,
    Shortcut,
    Photo,
}

fn trace(path: &str) -> Option<Trace> {
    let p = path.to_ascii_lowercase().replace('\\', "/");
    let name = p.rsplit('/').next().unwrap_or("");
    Some(match name {
        "history" | "places.sqlite" | "history.db" => Trace::Browser,
        "system" if p.ends_with("/config/system") => Trace::System,
        "software" if p.ends_with("/config/software") => Trace::Software,
        "ntuser.dat" => Trace::User,
        _ => match name.rsplit_once('.')?.1 {
            "lnk" => Trace::Shortcut,
            "jpg" | "jpeg" | "heic" | "tif" | "tiff" | "dng" | "cr2" | "nef" | "arw" => {
                Trace::Photo
            }
            _ => return None,
        },
    })
}

fn user_of(path: &str) -> String {
    let p = path.replace('\\', "/");
    let mut parts = p.split('/');
    while let Some(x) = parts.next() {
        if x.eq_ignore_ascii_case("users") || x == "home" || x == "Documents and Settings" {
            return parts.next().unwrap_or("").into();
        }
    }
    String::new()
}

fn filetime(t: u64) -> Option<i64> {
    let s = rx_fs::filetime_to_unix(t);
    // 1980 to 2100: anything else is an empty or damaged field.
    (315_532_800..4_102_444_800).contains(&s).then_some(s)
}

/// Collects items from one file.
struct Out<'a> {
    items: &'a mut Vec<Item>,
    source: &'a str,
    deleted: bool,
}

impl Out<'_> {
    fn add(
        &mut self,
        kind: Kind,
        time: Option<i64>,
        what: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.items.push(Item {
            kind,
            time,
            user: user_of(self.source),
            what: what.into(),
            detail: detail.into(),
            source: self.source.into(),
            deleted: self.deleted,
        });
    }
}

/// Read every trace on a disk or image, or in a folder. `progress` gets
/// (stage, done, total) and returns false to stop.
pub fn collect(
    source: &Path,
    kinds: &[Kind],
    mut progress: impl FnMut(&str, u64, u64) -> bool,
) -> Result<Found> {
    let mut out = Found::default();
    let wanted = |p: &str| {
        trace(p).filter(|t| match t {
            Trace::Browser => kinds.contains(&Kind::Web) || kinds.contains(&Kind::Download),
            Trace::Photo => kinds.contains(&Kind::Photo),
            _ => kinds
                .iter()
                .any(|k| matches!(k, Kind::Usb | Kind::Program | Kind::File | Kind::System)),
        })
    };
    if source.is_dir() {
        let files = walkdir::WalkDir::new(source)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file());
        for (n, e) in files.enumerate() {
            if !progress("files", n as u64, 0) {
                out.cancelled = true;
                break;
            }
            let path = e.path().display().to_string();
            let Some(t) = wanted(&path) else { continue };
            let time = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            let limit = if t == Trace::Photo {
                PHOTO_HEAD as u64
            } else {
                MAX_FILE
            };
            let read = |p: &str| -> io::Result<Vec<u8>> {
                let mut b = Vec::new();
                std::fs::File::open(p)?.take(limit).read_to_end(&mut b)?;
                Ok(b)
            };
            match read(&path) {
                Ok(b) => {
                    let wal = (t == Trace::Browser).then(|| read(&format!("{path}-wal")).ok());
                    parse(t, b, wal.flatten(), time, &path, false, &mut out);
                }
                Err(e) => out.failed.push(format!("{path}: {e}")),
            }
        }
    } else {
        let src = FileSource::open(source)?;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let opts = rx_fs::undelete::Options {
            include_live: true,
            cancel: Some(stop.clone()),
        };
        let r = rx_fs::undelete::scan_source(&src, &opts, &mut |s, d, t| {
            if !progress(s, d, t) {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        if r.cancelled {
            out.cancelled = true;
            return Ok(out);
        }
        if r.volumes.is_empty() {
            bail!("no supported filesystem found");
        }
        for v in &r.volumes {
            if let Some(e) = &v.error {
                out.failed.push(format!("volume at {}: {e}", v.offset));
            }
        }
        let files: Vec<_> = r
            .entries
            .iter()
            .filter(|e| !e.is_dir && e.size > 0)
            .collect();
        for (n, e) in files.iter().enumerate() {
            if n % 256 == 0 && !progress("reading traces", n as u64, files.len() as u64) {
                out.cancelled = true;
                break;
            }
            let Some(t) = wanted(&e.path) else { continue };
            let limit = if t == Trace::Photo {
                PHOTO_HEAD
            } else {
                MAX_FILE as usize
            };
            if t != Trace::Photo && e.size > MAX_FILE {
                out.failed.push(format!("{}: too big to read", e.path));
                continue;
            }
            let read = |e| {
                let mut h = Head(Vec::new(), limit);
                let r = rx_fs::undelete::recover(&src, e, &mut h);
                // Filling the buffer stops the copy early, on purpose.
                if r.is_ok() || h.0.len() == limit {
                    Ok(h.0)
                } else {
                    r.map(|_| vec![])
                }
            };
            match read(e) {
                Ok(b) => {
                    let wal = (t == Trace::Browser)
                        .then(|| {
                            let name = format!("{}-wal", e.path);
                            files.iter().find(|w| {
                                w.path == name
                                    && w.volume_offset == e.volume_offset
                                    && w.deleted == e.deleted
                            })
                        })
                        .flatten()
                        .and_then(|w| read(w).ok());
                    parse(t, b, wal, e.modified, &e.path, e.deleted, &mut out);
                }
                Err(x) => out.failed.push(format!("{}: {x:#}", e.path)),
            }
        }
    }
    out.items.retain(|i| kinds.contains(&i.kind));
    out.items
        .sort_by(|a, b| (b.time, &a.source, &a.what).cmp(&(a.time, &b.source, &b.what)));
    Ok(out)
}

/// Keeps the first bytes written and then refuses more.
struct Head(Vec<u8>, usize);
impl Write for Head {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = b.len().min(self.1 - self.0.len());
        self.0.extend_from_slice(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn parse(
    t: Trace,
    data: Vec<u8>,
    wal: Option<Vec<u8>>,
    modified: Option<i64>,
    source: &str,
    deleted: bool,
    found: &mut Found,
) {
    let before = found.items.len();
    let mut out = Out {
        items: &mut found.items,
        source,
        deleted,
    };
    let ok = match t {
        Trace::Browser => match Db::open(data, wal) {
            Some(db) => browser(&db, &mut out),
            // "History" is also an ordinary file name.
            None => !source.contains("User Data") && !source.contains("Firefox"),
        },
        Trace::Photo => {
            if let Some(p) = exif::read(&data) {
                let mut d = Vec::new();
                if !p.taken.is_empty() {
                    d.push(format!("taken {} (camera clock)", p.taken));
                }
                if let Some((la, lo)) = p.place {
                    d.push(format!("at {la:.6}, {lo:.6}"));
                }
                if !p.camera.is_empty() {
                    d.push(format!("with {}", p.camera));
                }
                let name = source.rsplit(['/', '\\']).next().unwrap_or(source);
                out.add(Kind::Photo, modified, name, d.join(", "));
            }
            true
        }
        Trace::Shortcut => {
            if let Some(target) = shortcut(&data) {
                out.add(
                    Kind::File,
                    modified,
                    target,
                    "shortcut, last updated when the file was opened",
                );
            }
            true
        }
        _ => match Hive::open(data) {
            Some(h) => {
                match t {
                    Trace::System => system(&h, &mut out),
                    Trace::Software => software(&h, &mut out),
                    _ => person(&h, &mut out),
                }
                true
            }
            None => false,
        },
    };
    if !ok && found.items.len() == before {
        found.failed.push(format!(
            "{source}{}: damaged, or not in the expected format",
            if deleted { " (deleted)" } else { "" }
        ));
    }
}

// ------------------------------------------------------------ browsers

fn browser(db: &Db, out: &mut Out) -> bool {
    use std::collections::HashMap;
    // Chrome counts microseconds from 1601.
    let chrome = |t: i64| filetime((t.max(0) as u64).saturating_mul(10));
    let unix = |t: i64| filetime((t.max(0) as u64 + 11_644_473_600) * 10_000_000);
    if db.has("urls") && db.has("visits") {
        let pages: HashMap<i64, (String, String)> = db
            .rows("urls", ["id", "url", "title"])
            .into_iter()
            .map(|[id, u, t]| (id.int(), (u.text().into(), t.text().into())))
            .collect();
        for [url, time] in db.rows("visits", ["url", "visit_time"]) {
            if let Some((u, t)) = pages.get(&url.int()) {
                out.add(Kind::Web, chrome(time.int()), u, t);
            }
        }
        for [path, target, time, size, from] in db.rows(
            "downloads",
            [
                "current_path",
                "target_path",
                "start_time",
                "total_bytes",
                "tab_url",
            ],
        ) {
            let p = if target.text().is_empty() {
                path
            } else {
                target
            };
            out.add(
                Kind::Download,
                chrome(time.int()),
                p.text(),
                format!("{} bytes from {}", size.int(), from.text()),
            );
        }
        return true;
    }
    if db.has("moz_places") {
        let pages: HashMap<i64, (String, String)> = db
            .rows("moz_places", ["id", "url", "title"])
            .into_iter()
            .map(|[id, u, t]| (id.int(), (u.text().into(), t.text().into())))
            .collect();
        for [place, time] in db.rows("moz_historyvisits", ["place_id", "visit_date"]) {
            if let Some((u, t)) = pages.get(&place.int()) {
                out.add(Kind::Web, unix(time.int() / 1_000_000), u, t);
            }
        }
        for [place, content, time] in db.rows("moz_annos", ["place_id", "content", "dateAdded"]) {
            if content.text().starts_with("file://") {
                let from = pages.get(&place.int()).map_or("", |p| &p.0);
                out.add(
                    Kind::Download,
                    unix(time.int() / 1_000_000),
                    content.text(),
                    format!("from {from}"),
                );
            }
        }
        return true;
    }
    if db.has("history_items") && db.has("history_visits") {
        let pages: HashMap<i64, String> = db
            .rows("history_items", ["id", "url"])
            .into_iter()
            .map(|[id, u]| (id.int(), u.text().into()))
            .collect();
        for [item, time, title] in
            db.rows("history_visits", ["history_item", "visit_time", "title"])
        {
            if let Some(u) = pages.get(&item.int()) {
                // Safari counts seconds from 2001.
                out.add(
                    Kind::Web,
                    unix(time.real() as i64 + 978_307_200),
                    u,
                    title.text(),
                );
            }
        }
        return true;
    }
    false
}

// ------------------------------------------------------------ registry

fn system(h: &Hive, out: &mut Out) {
    let current = h
        .key("Select")
        .and_then(|k| k.value_named("Current"))
        .and_then(|v| u32_at(&v.data, 0))
        .unwrap_or(1);
    let Some(set) = h.key(&format!("ControlSet{current:03}")) else {
        return;
    };
    if let Some(k) = set.key("Control\\ComputerName\\ComputerName") {
        if let Some(v) = k.value_named("ComputerName") {
            out.add(Kind::System, None, v.text(), "computer name");
        }
    }
    if let Some(k) = set.key("Control\\TimeZoneInformation") {
        if let Some(v) = k.value_named("TimeZoneKeyName") {
            out.add(Kind::System, None, v.text(), "time zone");
        }
    }
    let Some(usb) = set.key("Enum\\USBSTOR") else {
        return;
    };
    for model in usb.subkeys() {
        for unit in model.subkeys() {
            let name = unit
                .value_named("FriendlyName")
                .map_or_else(|| model.name(), |v| v.text());
            let id = unit.name();
            // Windows makes up a serial number, with & second, when the drive has none.
            let serial = if id.as_bytes().get(1) == Some(&b'&') {
                "no serial number of its own".into()
            } else {
                format!("serial {}", id.split('&').next().unwrap_or(""))
            };
            let props = unit.key("Properties\\{83da6326-97a6-4088-9453-a1923f573b29}");
            let mut any = false;
            for (code, label) in [
                ("0064", "first connected"),
                ("0066", "last connected"),
                ("0067", "last removed"),
            ] {
                let t = props
                    .and_then(|p| p.key(code))
                    .and_then(|k| k.values().into_iter().next())
                    .and_then(|v| filetime(u64_at(&v.data, 0)?));
                if t.is_some() {
                    any = true;
                    out.add(Kind::Usb, t, &name, format!("{label}, {serial}"));
                }
            }
            if !any {
                out.add(
                    Kind::Usb,
                    filetime(unit.changed()),
                    &name,
                    format!("record last changed, {serial}"),
                );
            }
        }
    }
}

fn software(h: &Hive, out: &mut Out) {
    if let Some(k) = h.key("Microsoft\\Windows NT\\CurrentVersion") {
        let get = |n| k.value_named(n).map(|v| v.text()).unwrap_or_default();
        let installed = k
            .value_named("InstallDate")
            .and_then(|v| u32_at(&v.data, 0))
            .map(|t| t as i64);
        out.add(
            Kind::System,
            installed,
            format!("{} build {}", get("ProductName"), get("CurrentBuild")),
            "Windows version, with its install date",
        );
    }
    if let Some(k) = h.key("Microsoft\\Windows\\CurrentVersion\\Run") {
        autostart(&k, "everyone", out);
    }
}

fn autostart(k: &Key, who: &str, out: &mut Out) {
    for v in k.values() {
        out.add(
            Kind::Program,
            None,
            v.text(),
            format!("starts with Windows for {who}: {}", v.name),
        );
    }
}

fn person(h: &Hive, out: &mut Out) {
    let Some(cv) = h.key("Software\\Microsoft\\Windows\\CurrentVersion") else {
        return;
    };
    if let Some(k) = cv.key("Run") {
        autostart(&k, "this user", out);
    }
    if let Some(ua) = cv.key("Explorer\\UserAssist") {
        for k in ua.subkeys().iter().filter_map(|k| k.key("Count")) {
            for v in k.values() {
                let name = rot13(&v.name);
                let runs = u32_at(&v.data, 4).unwrap_or(0);
                if v.data.len() == 72 && !name.starts_with("UEME_") {
                    let t = u64_at(&v.data, 60).and_then(filetime);
                    if t.is_some() || runs > 0 {
                        out.add(
                            Kind::Program,
                            t,
                            name,
                            format!("last run, started {runs} time(s)"),
                        );
                    }
                }
            }
        }
    }
    // Lists where only the newest entry's time is known: the key's own.
    if let Some(k) = cv.key("Explorer\\RecentDocs") {
        let newest = k
            .value_named("MRUListEx")
            .and_then(|v| u32_at(&v.data, 0))
            .map(|n| n.to_string());
        for v in k.values() {
            if v.name.parse::<u32>().is_ok() {
                let t = (Some(&v.name) == newest.as_ref()).then(|| filetime(k.changed()));
                out.add(Kind::File, t.flatten(), utf16z(&v.data), "recently opened");
            }
        }
    }
    for (path, first, detail, kind) in [
        (
            "Explorer\\TypedPaths",
            "url1",
            "typed in File Explorer",
            Kind::File,
        ),
        (
            "Explorer\\RunMRU",
            "",
            "typed in the Run box",
            Kind::Program,
        ),
    ] {
        if let Some(k) = cv.key(path) {
            for v in k.values().iter().filter(|v| v.name != "MRUList") {
                let t = (v.name == first).then(|| filetime(k.changed()));
                let text = v.text();
                out.add(kind, t.flatten(), text.trim_end_matches("\\1"), detail);
            }
        }
    }
    if let Some(k) = h.key("Software\\Microsoft\\Internet Explorer\\TypedURLs") {
        for v in k.values() {
            let t = (v.name == "url1").then(|| filetime(k.changed()));
            out.add(
                Kind::Web,
                t.flatten(),
                v.text(),
                "typed in Internet Explorer",
            );
        }
    }
}

fn rot13(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='m' | 'A'..='M' => (c as u8 + 13) as char,
            'n'..='z' | 'N'..='Z' => (c as u8 - 13) as char,
            _ => c,
        })
        .collect()
}

/// The file a Windows shortcut (.lnk) points to.
fn shortcut(b: &[u8]) -> Option<String> {
    if u32_at(b, 0)? != 0x4C || u32_at(b, 4)? != 0x0002_1401 {
        return None;
    }
    let flags = u32_at(b, 20)?;
    let mut at = 76;
    if flags & 1 != 0 {
        at += 2 + u16_at(b, at)? as usize;
    }
    if flags & 2 == 0 {
        return None;
    }
    let info = b.get(at..at.checked_add(u32_at(b, at)? as usize)?)?;
    if u32_at(info, 8)? & 1 == 0 {
        return None;
    }
    // Newer shortcuts also hold the path in Unicode.
    if u32_at(info, 4)? >= 0x24 {
        let s = utf16z(info.get(u32_at(info, 28)? as usize..)?);
        if !s.is_empty() {
            return Some(s);
        }
    }
    let p = info.get(u32_at(info, 16)? as usize..)?;
    let p = p.split(|&c| c == 0).next()?;
    Some(String::from_utf8_lossy(p).into_owned()).filter(|s| !s.is_empty())
}

pub fn write_csv(f: &Found, mut w: impl Write) -> io::Result<()> {
    writeln!(w, "time,kind,user,item,detail,source,source_state")?;
    for i in &f.items {
        writeln!(
            w,
            "{},{},{},{},{},{},{}",
            i.time.map(crate::utc).unwrap_or_default(),
            i.kind.name(),
            crate::csv(&i.user),
            crate::csv(&i.what),
            crate::csv(&i.detail),
            crate::csv(&i.source),
            if i.deleted { "deleted" } else { "live" }
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_recognised() {
        assert!(trace("/Users/Ann/NTUSER.DAT") == Some(Trace::User));
        assert!(trace("C:\\Windows\\System32\\config\\SYSTEM") == Some(Trace::System));
        assert!(trace("/x/system").is_none());
        assert_eq!(user_of("/Users/Ann/AppData/x"), "Ann");
        assert_eq!(user_of("C:\\Users\\Ann\\x"), "Ann");
        assert_eq!(user_of("/data/x"), "");
    }

    #[test]
    fn odd_input_is_safe() {
        assert_eq!(rot13("Puebzr.rkr"), "Chrome.exe");
        assert!(filetime(0).is_none());
        assert!(shortcut(&[0; 200]).is_none());
        let mut b = vec![0xFF; 200];
        b[..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        b[4..8].copy_from_slice(&0x21401u32.to_le_bytes());
        assert!(shortcut(&b).is_none());
    }
}
