//! DiskWitness desktop app. A thin Tauri shell: every command calls the same
//! library crates as the CLI, so both give identical results. Long jobs run
//! on a blocking thread and stream progress to the UI as events.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rx_evidence::{hash_bytes, hash_file, Method, RecoveredItem, Report};
use rx_media::{BlockSource, FileSource, SliceSource};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    format!("{e:#}")
}

/// One shared Stop flag; each long job resets it when it starts.
#[derive(Default)]
struct Cancel(Arc<AtomicBool>);

impl Cancel {
    fn fresh(&self) -> Arc<AtomicBool> {
        self.0.store(false, Ordering::Relaxed);
        self.0.clone()
    }
}

#[derive(Clone, Serialize)]
struct Progress {
    task: &'static str,
    pos: u64,
    total: u64,
    found: u64,
    message: String,
}

/// Rate-limits progress events so the UI stays smooth.
struct Throttle(Instant);
impl Throttle {
    fn new() -> Self {
        Self(Instant::now() - Duration::from_secs(1))
    }
    fn ready(&mut self) -> bool {
        if self.0.elapsed() >= Duration::from_millis(80) {
            self.0 = Instant::now();
            true
        } else {
            false
        }
    }
}

fn emit(app: &AppHandle, p: Progress) {
    let _ = app.emit("rx://progress", p);
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> CmdResult<T> + Send + 'static,
) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(err)?
}

// ------------------------------------------------------------------ system

#[derive(Serialize)]
struct SystemInfo {
    is_admin: bool,
    os: &'static str,
    version: &'static str,
}

fn is_admin() -> bool {
    if cfg!(windows) {
        FileSource::open(r"\\.\PhysicalDrive0").is_ok()
    } else {
        std::env::var("USER").map(|u| u == "root").unwrap_or(false)
    }
}

#[tauri::command]
fn system_info() -> SystemInfo {
    SystemInfo {
        is_admin: is_admin(),
        os: std::env::consts::OS,
        version: env!("CARGO_PKG_VERSION"),
    }
}

#[derive(Serialize, Default)]
struct SourceEntry {
    /// Path to open for raw reads (`\\.\PhysicalDrive0`, `\\.\C:`, image path)
    path: String,
    /// Mounted folder for file-level tools (`C:\`), if any
    mount: Option<String>,
    kind: &'static str,
    title: String,
    detail: String,
    size: u64,
    /// A USB stick, memory card or other drive that is not built in.
    removable: bool,
}

#[cfg(windows)]
fn wmi_json(query: &str) -> Vec<serde_json::Value> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = format!("{query} | ConvertTo-Json -Compress");
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(out) = out else { return vec![] };
    match serde_json::from_slice::<serde_json::Value>(&out.stdout) {
        Ok(serde_json::Value::Array(a)) => a,
        Ok(v @ serde_json::Value::Object(_)) => vec![v],
        _ => vec![],
    }
}

#[tauri::command]
async fn list_sources() -> CmdResult<Vec<SourceEntry>> {
    blocking(|| {
        let mut v = Vec::new();
        #[cfg(windows)]
        {
            let s = |j: &serde_json::Value, k: &str| j.get(k).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let n = |j: &serde_json::Value, k: &str| j.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
            for d in wmi_json(
                "Get-CimInstance Win32_DiskDrive | Select-Object Index,Model,Size,InterfaceType,MediaType,Partitions",
            ) {
                let idx = n(&d, "Index");
                v.push(SourceEntry {
                    path: format!(r"\\.\PhysicalDrive{idx}"),
                    mount: None,
                    kind: "disk",
                    title: s(&d, "Model"),
                    detail: format!("Disk {idx} · {} · {} partition(s)", s(&d, "InterfaceType"), n(&d, "Partitions")),
                    size: n(&d, "Size"),
                    removable: s(&d, "InterfaceType") == "USB"
                        || s(&d, "MediaType").contains("Removable"),
                });
            }
            for d in wmi_json(
                "Get-CimInstance Win32_LogicalDisk | Select-Object DeviceID,VolumeName,Size,FreeSpace,FileSystem,DriveType",
            ) {
                let id = s(&d, "DeviceID");
                if id.is_empty() || n(&d, "DriveType") == 4 {
                    continue; // skip network drives
                }
                let label = s(&d, "VolumeName");
                v.push(SourceEntry {
                    path: format!(r"\\.\{id}"),
                    mount: Some(format!(r"{id}\")),
                    kind: "volume",
                    title: if label.is_empty() { format!("Local Disk ({id})") } else { format!("{label} ({id})") },
                    detail: format!("{} · {} free", s(&d, "FileSystem"), human(n(&d, "FreeSpace"))),
                    size: n(&d, "Size"),
                    removable: false,
                });
            }
        }
        #[cfg(unix)]
        {
            // Whole disks: /dev/disk0 (macOS) or /dev/sda, /dev/nvme0n1 (Linux).
            if let Ok(rd) = std::fs::read_dir("/dev") {
                let mut names: Vec<String> = rd
                    .filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| is_whole_disk(n))
                    .collect();
                names.sort();
                for name in names {
                    let raw = if cfg!(target_os = "macos") {
                        format!("/dev/r{name}")
                    } else {
                        format!("/dev/{name}")
                    };
                    let size = FileSource::open(&raw).map(|s| s.size()).unwrap_or(0);
                    v.push(SourceEntry {
                        path: raw,
                        mount: None,
                        kind: "disk",
                        title: name.clone(),
                        detail: format!("/dev/{name}"),
                        size,
                        removable: is_removable(&name),
                    });
                }
            }
            // Mounted volumes, for the file-level tools.
            let vols = if cfg!(target_os = "macos") { "/Volumes" } else { "/media" };
            if let Ok(rd) = std::fs::read_dir(vols) {
                for e in rd.filter_map(Result::ok) {
                    let p = e.path();
                    v.push(SourceEntry {
                        path: p.display().to_string(),
                        mount: Some(p.display().to_string()),
                        kind: "volume",
                        title: e.file_name().to_string_lossy().to_string(),
                        detail: "Mounted volume".into(),
                        size: 0,
                        removable: false,
                    });
                }
            }
        }
        Ok(v)
    })
    .await
}

#[cfg(unix)]
fn is_whole_disk(n: &str) -> bool {
    let digits_after = |p: &str| {
        n.strip_prefix(p)
            .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
    };
    if cfg!(target_os = "macos") {
        digits_after("disk")
    } else {
        (n.len() == 3 && (n.starts_with("sd") || n.starts_with("vd")))
            || digits_after("mmcblk")
            || n.strip_prefix("nvme")
                .is_some_and(|r| r.contains('n') && !r.contains('p'))
    }
}

#[cfg(target_os = "macos")]
fn is_removable(name: &str) -> bool {
    std::process::Command::new("diskutil")
        .args(["info", name])
        .output()
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout).lines().any(|l| {
                let l = l.trim();
                (l.starts_with("Device Location:") && l.ends_with("External"))
                    || (l.starts_with("Removable Media:") && l.ends_with("Removable"))
            })
        })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn is_removable(name: &str) -> bool {
    let sys = format!("/sys/block/{name}");
    std::fs::read_to_string(format!("{sys}/removable")).is_ok_and(|s| s.trim() == "1")
        || std::fs::canonicalize(&sys).is_ok_and(|p| p.to_string_lossy().contains("/usb"))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn human(n: u64) -> String {
    let u = ["B", "KB", "MB", "GB", "TB"];
    let mut f = n as f64;
    let mut i = 0;
    while f >= 1000.0 && i < u.len() - 1 {
        f /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{f:.1} {}", u[i])
    }
}

#[tauri::command]
fn open_path(path: String) -> CmdResult<()> {
    #[cfg(windows)]
    let r = std::process::Command::new("explorer").arg(&path).spawn();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(&path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(&path).spawn();
    r.map(|_| ()).map_err(err)
}

#[tauri::command]
fn open_url(url: String) -> CmdResult<()> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("only web links can be opened".into());
    }
    #[cfg(windows)]
    let r = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", &url])
        .spawn();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(&url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(&url).spawn();
    r.map(|_| ()).map_err(err)
}

#[tauri::command]
fn relaunch_admin(app: AppHandle) -> CmdResult<()> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(err)?;
        let script = format!(
            "Start-Process -FilePath '{}' -Verb RunAs",
            exe.display().to_string().replace('\'', "''")
        );
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .status()
            .map_err(err)?;
        if status.success() {
            app.exit(0);
            return Ok(());
        }
        Err("Elevation was cancelled".into())
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Err("Restart DiskWitness with sudo to read raw devices".into())
    }
}

#[tauri::command]
fn cancel(c: State<'_, Cancel>) {
    c.0.store(true, Ordering::Relaxed);
}

// ------------------------------------------------------------------ disk

#[derive(Serialize)]
struct PartitionView {
    #[serde(flatten)]
    p: rx_partition::Partition,
    offset: u64,
    length: u64,
    filesystem: Option<rx_fs::bootsector::BootInfo>,
}

#[derive(Serialize)]
struct DiskView {
    source: String,
    size: u64,
    scheme: Option<String>,
    partitions: Vec<PartitionView>,
    warnings: Vec<String>,
    bare_filesystem: Option<rx_fs::bootsector::BootInfo>,
    gpt_primary_ok: Option<bool>,
    gpt_backup_ok: Option<bool>,
}

#[tauri::command]
async fn disk_info(path: String) -> CmdResult<DiskView> {
    blocking(move || {
        let src = FileSource::open(&path).map_err(err)?;
        let t = rx_partition::volumes(&src).map_err(err)?;
        let partitions = t
            .partitions
            .into_iter()
            .map(|p| {
                let slice = SliceSource {
                    inner: &src,
                    start: p.offset(),
                    len: p.len(),
                };
                let filesystem = slice
                    .read_vec(0, 512)
                    .ok()
                    .and_then(|b| rx_fs::bootsector::identify(&b));
                PartitionView {
                    offset: p.offset(),
                    length: p.len(),
                    p,
                    filesystem,
                }
            })
            .collect::<Vec<_>>();
        let bare = if partitions.is_empty() {
            src.read_vec(0, 512)
                .ok()
                .and_then(|b| rx_fs::bootsector::identify(&b))
        } else {
            None
        };
        Ok(DiskView {
            source: src.describe(),
            size: src.size(),
            scheme: partitions
                .first()
                .map(|p| format!("{:?}", p.p.scheme).to_uppercase()),
            partitions,
            warnings: t.warnings,
            bare_filesystem: bare,
            gpt_primary_ok: t.gpt_primary_ok,
            gpt_backup_ok: t.gpt_backup_ok,
        })
    })
    .await
}

#[tauri::command]
async fn read_hex(path: String, offset: u64, len: usize) -> CmdResult<Vec<u8>> {
    blocking(move || {
        let src = FileSource::open(&path).map_err(err)?;
        src.read_vec(offset, len.min(64 * 1024)).map_err(err)
    })
    .await
}

#[tauri::command]
async fn find_partitions(app: AppHandle, path: String) -> CmdResult<Vec<rx_repair::lost::Volume>> {
    blocking(move || {
        let src = FileSource::open_raw(&path).map_err(err)?;
        let total = src.size();
        let mut th = Throttle::new();
        Ok(rx_repair::lost::find(&src, |pos| {
            if th.ready() {
                emit(
                    &app,
                    Progress {
                        task: "partitions",
                        pos,
                        total,
                        found: 0,
                        message: String::new(),
                    },
                );
            }
        }))
    })
    .await
}

// ------------------------------------------------------------------ carving

#[derive(Serialize)]
struct CarverInfo {
    name: &'static str,
    ext: &'static str,
}

#[tauri::command]
fn list_carvers() -> Vec<CarverInfo> {
    rx_carve::default_carvers()
        .iter()
        .map(|c| CarverInfo {
            name: c.name(),
            ext: c.ext(),
        })
        .collect()
}

#[derive(Clone, Serialize)]
struct CarvedFile {
    name: String,
    format: &'static str,
    ext: &'static str,
    offset: u64,
    len: u64,
    sha256: String,
    verdict: rx_carve::quality::Verdict,
    reason: String,
    /// 2 if it was put together from two places.
    pieces: usize,
}

#[derive(Serialize)]
struct CarveSummary {
    out_dir: String,
    files: Vec<CarvedFile>,
    cancelled: bool,
    bytes_scanned: u64,
}

fn guard_output(source: &str, out: &Path) -> CmdResult<()> {
    if rx_media::raid::is_config(Path::new(source)) {
        let c = rx_media::raid::RaidConfig::load(Path::new(source)).map_err(err)?;
        for m in c.members.iter().flatten() {
            guard_output(&m.path.display().to_string(), out)?;
        }
    }
    if rx_repair::on_same_drive(source, out) {
        return Err("The output folder is on the drive you are recovering from. Writing there could overwrite \
             the files you want back. Choose a folder on another drive."
            .into());
    }
    let s = source.to_ascii_uppercase();
    let o = std::path::absolute(out)
        .unwrap_or(out.to_path_buf())
        .to_string_lossy()
        .to_ascii_uppercase();
    if let Some(vol) = s.strip_prefix(r"\\.\") {
        if vol.len() == 2 && vol.ends_with(':') && o.starts_with(vol) {
            return Err(format!(
                "The output folder is on {vol}, the drive you are recovering from. Writing there could overwrite \
                 the files you want back. Choose a folder on another drive."
            ));
        }
    }
    Ok(())
}

#[tauri::command]
async fn start_carve(
    app: AppHandle,
    c: State<'_, Cancel>,
    source: String,
    out_dir: String,
    types: Vec<String>,
    align: u64,
    pieces: bool,
) -> CmdResult<CarveSummary> {
    let flag = c.fresh();
    blocking(move || {
        let out = PathBuf::from(&out_dir);
        guard_output(&source, &out)?;
        let src = FileSource::open(&source).map_err(err)?;
        let mut carvers = rx_carve::default_carvers();
        if !types.is_empty() {
            carvers.retain(|c| types.iter().any(|t| t == c.ext()));
        }
        if carvers.is_empty() {
            return Err("Select at least one file type".into());
        }
        std::fs::create_dir_all(&out).map_err(err)?;
        let total = src.size();
        let opts = rx_carve::ScanOptions {
            align: align.max(1),
            cancel: Some(flag.clone()),
            ..Default::default()
        };
        use rx_carve::join::{rejoin, Broken, JoinOptions, Piece, Range};
        use rx_carve::quality::Verdict;
        let files = std::cell::RefCell::new(Vec::<CarvedFile>::new());
        let report = std::cell::RefCell::new(Report::new());
        let checked = std::cell::RefCell::new(Vec::new());
        let last_pos = std::cell::Cell::new(0u64);
        let mut th = Throttle::new();
        let save = |p: &Piece| {
            let first = p.ranges[0].offset;
            let name = format!("f{first:012x}.{}", p.ext);
            if std::fs::write(out.join(&name), &p.data).is_err() {
                return;
            }
            let hashes = hash_bytes(&p.data);
            let f = CarvedFile {
                name: name.clone(),
                format: p.format,
                ext: p.ext,
                offset: first,
                len: p.data.len() as u64,
                sha256: hashes.sha256.clone(),
                verdict: p.quality.verdict,
                reason: p.quality.reason.clone(),
                pieces: p.ranges.len(),
            };
            let _ = app.emit("rx://carved", f.clone());
            files.borrow_mut().push(f);
            checked
                .borrow_mut()
                .push((p.quality.clone(), p.ranges.clone()));
            report.borrow_mut().items.push(RecoveredItem {
                output_path: name,
                source: src.describe(),
                source_offset: Some(first),
                length: p.data.len() as u64,
                hashes,
                method: Method::Carved {
                    signature: p.format.into(),
                    validated: p.quality.verdict != Verdict::Damaged,
                },
                ai_assisted: false,
            });
        };
        let broken = std::cell::RefCell::new(Vec::new());
        let mut whole = Vec::new();
        rx_carve::scan_all(
            &src,
            &carvers,
            &opts,
            |h| {
                let quality = rx_carve::quality::check(&src, h);
                if pieces && quality.verdict == Verdict::Damaged && Broken::joinable(h.format) {
                    broken.borrow_mut().push(Broken {
                        offset: h.offset,
                        format: h.format,
                        hit: Some((h.clone(), quality)),
                    });
                    return false;
                }
                let range = Range {
                    offset: h.offset,
                    length: h.len,
                };
                if quality.verdict == Verdict::Complete {
                    whole.push(range);
                }
                if let Ok(data) = src.read_vec(h.offset, h.len as usize) {
                    save(&Piece {
                        format: h.format,
                        ext: h.ext,
                        ranges: vec![range],
                        data,
                        quality,
                    });
                }
                true
            },
            |offset, format| {
                if pieces && Broken::joinable(format) {
                    broken.borrow_mut().push(Broken {
                        offset,
                        format,
                        hit: None,
                    });
                }
            },
            |pos| {
                last_pos.set(pos);
                if th.ready() {
                    emit(
                        &app,
                        Progress {
                            task: "carve",
                            pos,
                            total,
                            found: files.borrow().len() as u64,
                            message: String::new(),
                        },
                    );
                }
            },
        );
        if pieces {
            let mut th = Throttle::new();
            let opts = JoinOptions {
                cancel: Some(flag.clone()),
                ..Default::default()
            };
            rejoin(
                &src,
                broken.into_inner(),
                &whole,
                &opts,
                |p| save(&p),
                |i, all| {
                    if th.ready() {
                        emit(
                            &app,
                            Progress {
                                task: "join",
                                pos: i as u64,
                                total: all as u64,
                                found: files.borrow().len() as u64,
                                message: String::new(),
                            },
                        );
                    }
                },
            );
        }
        let mut json = serde_json::to_value(&*report.borrow()).map_err(err)?;
        let items = json["items"].as_array_mut().into_iter().flatten();
        for (item, (quality, ranges)) in items.zip(checked.borrow().iter()) {
            item["quality"] = serde_json::to_value(quality).map_err(err)?;
            item["ranges"] = serde_json::to_value(ranges).map_err(err)?;
        }
        std::fs::write(
            out.join("diskwitness-report.json"),
            serde_json::to_vec_pretty(&json).map_err(err)?,
        )
        .map_err(err)?;
        Ok(CarveSummary {
            out_dir,
            files: files.into_inner(),
            cancelled: flag.load(Ordering::Relaxed),
            bytes_scanned: last_pos.get(),
        })
    })
    .await
}

// ------------------------------------------------------------------ imaging

#[derive(Serialize)]
struct Imaged {
    #[serde(flatten)]
    map: rx_media::imaging::ImageMap,
    e01: Option<rx_media::ewf::write::Created>,
}

/// Make an evidence image, then read it back and check it.
fn make_e01(
    app: &AppHandle,
    src: &dyn BlockSource,
    dest: &Path,
    info: &rx_media::ewf::EwfInfo,
    stop: &AtomicBool,
) -> CmdResult<Option<rx_media::ewf::write::Created>> {
    let mut th = Throttle::new();
    let mut say = |pos, total, found, message: &str| {
        if th.ready() {
            emit(
                app,
                Progress {
                    task: "image",
                    pos,
                    total,
                    found,
                    message: message.into(),
                },
            );
        }
    };
    use rx_media::ewf::write::{create, SPLIT};
    let made = create(src, dest, info, SPLIT, |d, bad| {
        say(d, src.size(), bad, "");
        !stop.load(Ordering::Relaxed)
    })
    .map_err(|e| format!("{e:#}"))?;
    let Some(c) = made else {
        return Ok(None);
    };
    let back = FileSource::open(dest).map_err(err)?;
    let e = back.evidence().ok_or("The new image does not open.")?;
    let v = e.verify(|d, t| say(d, t, 0, "check"));
    if v.matches != Some(true) || v.md5 != c.md5 || !v.damaged.is_empty() {
        return Err("The image was not written correctly. Do not rely on it.".into());
    }
    Ok(Some(c))
}

/// Read a whole drive once and time every part of it. Read-only.
#[tauri::command]
async fn surface_scan(
    app: AppHandle,
    c: State<'_, Cancel>,
    source: String,
) -> CmdResult<rx_media::surface::Surface> {
    let flag = c.fresh();
    blocking(move || {
        let src = FileSource::open_raw(&source).map_err(err)?;
        let mut th = Throttle::new();
        Ok(rx_media::surface::scan(&src, |s| {
            if th.ready() {
                emit(
                    &app,
                    Progress {
                        task: "surface",
                        pos: s.done,
                        total: s.size,
                        found: s.bad_bytes(),
                        message: s.cells.iter().map(u8::to_string).collect(),
                    },
                );
            }
            !flag.load(Ordering::Relaxed)
        }))
    })
    .await
}

#[tauri::command]
async fn start_image(
    app: AppHandle,
    c: State<'_, Cancel>,
    case: State<'_, CaseState>,
    source: String,
    dest: String,
    limit: Option<u64>,
    e01: Option<rx_media::ewf::EwfInfo>,
) -> CmdResult<Imaged> {
    let flag = c.fresh();
    let case = case.0.clone();
    blocking(move || {
        let dest = PathBuf::from(dest);
        guard_output(&source, &dest)?;
        case_log(
            &case,
            "imaging started",
            &format!("{source} to {}", dest.display()),
        )?;
        let whole = FileSource::open(&source).map_err(err)?;
        let src = rx_media::SliceSource {
            len: limit.unwrap_or(u64::MAX).min(whole.size()),
            start: 0,
            inner: &whole,
        };
        if let Some(info) = &e01 {
            let c = make_e01(&app, &src, &dest, info, &flag)?;
            let note = match &c {
                Some(c) => format!(
                    "{} file(s), MD5 {}, SHA-1 {}, read back and verified; {} unreadable bytes",
                    c.files.len(),
                    c.md5,
                    c.sha1,
                    c.bad.iter().map(|b| b.1).sum::<u64>()
                ),
                None => "stopped, unfinished files removed".into(),
            };
            case_log(
                &case,
                "imaging finished",
                &format!("{}: {note}", dest.display()),
            )?;
            let bad = c.as_ref().map(|c| c.bad.clone()).unwrap_or_default();
            let lost: u64 = bad.iter().map(|b| b.1).sum();
            let done = if c.is_some() { src.len } else { 0 };
            return Ok(Imaged {
                map: rx_media::imaging::ImageMap {
                    source: whole.describe(),
                    size: src.len,
                    next_offset: done,
                    good_bytes: done.saturating_sub(lost),
                    bad,
                },
                e01: c,
            });
        }
        let map = PathBuf::from(format!("{}.map.json", dest.display()));
        let opts = rx_media::imaging::ImagingOptions {
            cancel: Some(flag),
            ..Default::default()
        };
        let mut th = Throttle::new();
        let m = rx_media::imaging::image(&src, &dest, &map, &opts, |m| {
            if th.ready() {
                emit(
                    &app,
                    Progress {
                        task: "image",
                        pos: m.next_offset,
                        total: m.size,
                        found: m.bad_bytes(),
                        message: String::new(),
                    },
                );
            }
        })
        .map_err(err)?;
        // Hashing re-reads the whole image, so only do it for a case.
        if case.lock().unwrap().is_some() {
            let note = if m.complete() {
                let (h, _) = hash_file(&dest).map_err(err)?;
                format!("complete, SHA-256 {}", h.sha256)
            } else {
                format!("stopped at {} of {} bytes", m.next_offset, m.size)
            };
            case_log(
                &case,
                "imaging finished",
                &format!(
                    "{}: {note}; {} unreadable bytes",
                    dest.display(),
                    m.bad_bytes()
                ),
            )?;
        }
        Ok(Imaged { map: m, e01: None })
    })
    .await
}

// ------------------------------------------------------------------ virtual machines

#[derive(Serialize)]
struct VmApp {
    #[serde(flatten)]
    app: rx_vm::machines::Detected,
    formats: &'static [rx_vm::Format],
    machines: Vec<rx_vm::Machine>,
    error: Option<String>,
}

#[tauri::command]
async fn vm_apps() -> CmdResult<Vec<VmApp>> {
    blocking(|| {
        Ok(rx_vm::detect()
            .into_iter()
            .map(|d| {
                let (machines, error) = match d.tool.as_ref().map(|_| rx_vm::list(d.app)) {
                    Some(Ok(m)) => (m, None),
                    Some(Err(e)) => (vec![], Some(format!("{e:#}"))),
                    None => (vec![], None),
                };
                VmApp {
                    formats: d.app.formats(),
                    app: d,
                    machines,
                    error,
                }
            })
            .collect())
    })
    .await
}

#[derive(serde::Deserialize)]
struct VmCopy {
    source: String,
    out: String,
    format: String,
    verify: bool,
    decrypted: bool,
    anyway: bool,
}

impl VmCopy {
    fn options(&self) -> CmdResult<rx_vm::Options> {
        let format = rx_vm::Format::parse(&self.format).ok_or("unknown kind of virtual disk")?;
        guard_output(&self.source, Path::new(&self.out))?;
        Ok(rx_vm::Options {
            verify: self.verify,
            decrypted: self.decrypted,
            even_if_tight: self.anyway,
            ..rx_vm::Options::new(&self.source, &self.out, format)
        })
    }
}

#[tauri::command]
async fn vm_check(copy: VmCopy) -> CmdResult<rx_vm::convert::Check> {
    blocking(move || rx_vm::check(&copy.options()?).map_err(err)).await
}

/// `None` when stopped; the unfinished file is removed.
#[tauri::command]
async fn vm_convert(
    app: AppHandle,
    c: State<'_, Cancel>,
    case: State<'_, CaseState>,
    copy: VmCopy,
) -> CmdResult<Option<rx_vm::Converted>> {
    let flag = c.fresh();
    let case = case.0.clone();
    blocking(move || {
        let o = copy.options()?;
        case_log(
            &case,
            "copy to a virtual disk started",
            &format!("{} to {}", copy.source, copy.out),
        )?;
        let mut th = Throttle::new();
        let r = rx_vm::convert(&o, |step, pos, total| {
            if th.ready() {
                emit(
                    &app,
                    Progress {
                        task: "vm",
                        pos,
                        total,
                        found: 0,
                        message: step.into(),
                    },
                );
            }
            !flag.load(Ordering::Relaxed)
        });
        let note = match &r {
            Ok(Some(d)) => format!(
                "SHA-256 of the disk inside {}; {} unreadable bytes",
                d.sha256, d.unreadable_bytes
            ),
            Ok(None) => "stopped, unfinished file removed".into(),
            Err(e) => format!("failed: {e:#}"),
        };
        case_log(
            &case,
            "copy to a virtual disk finished",
            &format!("{}: {note}", copy.out),
        )?;
        r.map_err(err)
    })
    .await
}

/// Attaches to the machine `id`, or to a new one called `name`.
#[tauri::command]
async fn vm_attach(
    case: State<'_, CaseState>,
    disk: PathBuf,
    app: String,
    id: Option<String>,
    name: Option<String>,
    memory_mb: Option<u32>,
) -> CmdResult<rx_vm::Attached> {
    let case = case.0.clone();
    blocking(move || {
        let app = rx_vm::App::parse(&app).ok_or("unknown program")?;
        let to = match (id, name) {
            (Some(id), _) => rx_vm::Target::Existing(id),
            (None, Some(name)) => rx_vm::Target::New {
                name: name.trim().into(),
                memory_mb: memory_mb.unwrap_or(rx_vm::machines::MEMORY_MB),
                folder: None,
            },
            _ => return Err("choose a virtual machine".into()),
        };
        let a = rx_vm::attach(&disk, app, &to).map_err(err)?;
        case_log(&case, "virtual disk attached", &a.done.join("; "))?;
        Ok(a)
    })
    .await
}

// ------------------------------------------------------------------ backup tapes

/// Tape drives that answer.
#[tauri::command]
async fn tape_drives() -> CmdResult<Vec<String>> {
    blocking(|| {
        Ok((0..8)
            .map(|n| {
                if cfg!(windows) {
                    format!(r"\\.\Tape{n}")
                } else {
                    format!("/dev/nst{n}")
                }
            })
            .filter(|p| std::fs::File::open(p).is_ok())
            .collect())
    })
    .await
}

#[derive(Default, Serialize)]
struct TapeResult {
    items: Vec<TapeItem>,
    files: u64,
    bytes: u64,
    problems: u64,
    saved: u64,
    notes: Vec<String>,
    stopped: bool,
    /// Why reading ended early.
    error: Option<String>,
}

#[derive(Serialize)]
struct TapeItem {
    #[serde(flatten)]
    entry: rx_tape::Entry,
    problem: Option<String>,
    saved: Option<PathBuf>,
}

/// Passes everything on until the user stops.
struct UntilStopped<'a> {
    to: rx_tape::Save<'a>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A file was started and not finished.
    open: bool,
}

impl UntilStopped<'_> {
    fn go_on(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.stop.load(Ordering::Relaxed), "stopped");
        Ok(())
    }
}

impl rx_tape::Sink for UntilStopped<'_> {
    fn start(&mut self, e: &rx_tape::Entry) -> anyhow::Result<bool> {
        self.go_on()?;
        let r = self.to.start(e)?;
        self.open = true;
        Ok(r)
    }
    fn write(&mut self, at: u64, data: &[u8]) -> anyhow::Result<()> {
        self.go_on()?;
        self.to.write(at, data)
    }
    fn finish(&mut self, size: Option<u64>, damage: Option<&str>) -> anyhow::Result<()> {
        self.open = false;
        self.to.finish(size, damage)
    }
    fn note(&mut self, text: String) {
        self.to.note(text)
    }
}

/// Lists the files on a tape, or with `out` copies them there.
#[tauri::command]
async fn tape_read(
    app: AppHandle,
    c: State<'_, Cancel>,
    case: State<'_, CaseState>,
    sources: Vec<PathBuf>,
    out: Option<PathBuf>,
    filter: String,
    older: bool,
) -> CmdResult<TapeResult> {
    const MOST: usize = 20_000;
    let flag = c.fresh();
    let case = case.0.clone();
    blocking(move || {
        let from = sources
            .iter()
            .map(|s| s.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let mut reels = Vec::new();
        for s in &sources {
            if let Some(out) = &out {
                guard_output(&s.display().to_string(), out)?;
            }
            reels.extend(rx_tape::open(s, 65536).map_err(err)?);
        }
        if let Some(out) = &out {
            let what = format!("{from} to {}", out.display());
            case_log(&case, "copying files from tape started", &what)?;
        }
        let filter = filter.trim().to_lowercase();
        let result = std::cell::RefCell::new(TapeResult::default());
        let mut th = Throttle::new();
        let save = rx_tape::Save::new(
            out.as_deref(),
            |e| filter.is_empty() || e.path.to_lowercase().contains(&filter),
            |e, problem, saved| {
                let r = &mut *result.borrow_mut();
                if matches!(e.kind, rx_tape::Kind::File | rx_tape::Kind::Hardlink) {
                    r.files += 1;
                    r.saved += saved.is_some() as u64;
                }
                r.bytes = r.bytes.saturating_add(e.size);
                r.problems += problem.is_some() as u64;
                if r.items.len() < MOST && e.kind != rx_tape::Kind::Folder {
                    r.items.push(TapeItem {
                        entry: e.clone(),
                        problem: problem.map(str::to_string),
                        saved: saved.map(Path::to_path_buf),
                    });
                }
                if th.ready() {
                    emit(
                        &app,
                        Progress {
                            task: "tape",
                            pos: r.bytes,
                            total: 0,
                            found: r.files,
                            message: e.path.clone(),
                        },
                    );
                }
            },
            |n| {
                let r = &mut *result.borrow_mut();
                if r.notes.len() < 200 {
                    r.notes.push(n);
                }
            },
        )
        .map_err(err)?;
        let mut sink = UntilStopped {
            to: save,
            stop: flag.clone(),
            open: false,
        };
        let end = rx_tape::read(&mut reels, &rx_tape::Options { older }, &mut sink);
        if sink.open {
            let _ = rx_tape::Sink::finish(&mut sink, None, Some("not read to its end"));
        }
        drop(sink);
        let mut r = result.into_inner();
        r.stopped = flag.load(Ordering::Relaxed);
        r.error = end.err().filter(|_| !r.stopped).map(|e| format!("{e:#}"));
        if out.is_some() {
            let what = format!(
                "{} of {} file(s) from {from}, {} with problems{}",
                r.saved,
                r.files,
                r.problems,
                if r.stopped { "; stopped" } else { "" }
            );
            case_log(&case, "copying files from tape finished", &what)?;
        }
        Ok(r)
    })
    .await
}

// ------------------------------------------------------------------ recycle bin

#[tauri::command]
async fn recycle_scan(dir: String) -> CmdResult<Vec<rx_fs::recyclebin::RecycleEntry>> {
    blocking(move || Ok(rx_fs::recyclebin::scan_dir(Path::new(&dir)))).await
}

#[tauri::command]
async fn recycle_restore(dir: String, dest: String, i_files: Vec<String>) -> CmdResult<usize> {
    blocking(move || {
        let dest = PathBuf::from(dest);
        std::fs::create_dir_all(&dest).map_err(err)?;
        let mut report = Report::new();
        for it in rx_fs::recyclebin::scan_dir(Path::new(&dir)) {
            if !i_files.iter().any(|f| Path::new(f) == it.i_file) {
                continue;
            }
            let Some(r) = &it.r_file else { continue };
            if r.is_dir() {
                continue;
            }
            let fname = it
                .original_path
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or("restored")
                .to_string();
            let mut to = dest.join(&fname);
            let mut k = 1;
            while to.exists() {
                to = dest.join(format!("{k}_{fname}"));
                k += 1;
            }
            std::fs::copy(r, &to).map_err(err)?;
            let (hashes, length) = hash_file(&to).map_err(err)?;
            report.items.push(RecoveredItem {
                output_path: to.display().to_string(),
                source: r.display().to_string(),
                source_offset: None,
                length,
                hashes,
                method: Method::RecycleBin {
                    original_path: it.original_path.clone(),
                },
                ai_assisted: false,
            });
        }
        report
            .write_json(&dest.join("diskwitness-report.json"))
            .map_err(err)?;
        Ok(report.items.len())
    })
    .await
}

// ------------------------------------------------------------------ ransomware

#[derive(Serialize)]
struct RansomScan {
    report: rx_ransom::scan::ScanReport,
    plan: Vec<rx_ransom::plan::Step>,
    shadows: Option<usize>,
    cancelled: bool,
}

#[tauri::command]
async fn ransom_scan(app: AppHandle, c: State<'_, Cancel>, dir: String) -> CmdResult<RansomScan> {
    let flag = c.fresh();
    blocking(move || {
        let db = rx_ransom::families::Db::builtin();
        let opts = rx_ransom::scan::ScanOptions {
            cancel: Some(flag.clone()),
            ..Default::default()
        };
        let mut th = Throttle::new();
        let report = rx_ransom::scan::scan(Path::new(&dir), &db, &opts, |n, p| {
            if th.ready() {
                emit(
                    &app,
                    Progress {
                        task: "ransom",
                        pos: n as u64,
                        total: 0,
                        found: 0,
                        message: p.display().to_string(),
                    },
                );
            }
        });
        let shadows = rx_ransom::shadow::list().ok().map(|v| v.len());
        let plan = rx_ransom::plan::recommend(&report, shadows);
        Ok(RansomScan {
            report,
            plan,
            shadows,
            cancelled: flag.load(Ordering::Relaxed),
        })
    })
    .await
}

#[tauri::command]
async fn shadows_list() -> CmdResult<Vec<rx_ransom::shadow::Shadow>> {
    blocking(|| rx_ransom::shadow::list().map_err(err)).await
}

#[tauri::command]
async fn shadows_copy(device: String, rel: String, dest: String) -> CmdResult<usize> {
    blocking(move || {
        rx_ransom::shadow::copy_out(&device, &rel, Path::new(&dest))
            .map(|v| v.len())
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn ransom_salvage(
    app: AppHandle,
    paths: Vec<String>,
    out_dir: String,
) -> CmdResult<Vec<rx_ransom::salvage::SalvageResult>> {
    blocking(move || {
        let out = PathBuf::from(&out_dir);
        // Expand folders; keep only files that are actually (partly) encrypted.
        let mut files: Vec<PathBuf> = Vec::new();
        for p in &paths {
            let p = PathBuf::from(p);
            if p.is_dir() {
                files.extend(
                    walkdir::WalkDir::new(&p)
                        .into_iter()
                        .filter_map(Result::ok)
                        .filter(|e| e.file_type().is_file())
                        .map(|e| e.into_path()),
                );
            } else {
                files.push(p);
            }
        }
        files.retain(|f| {
            rx_ransom::scan::analyze_file(f).is_ok_and(|v| {
                matches!(
                    v.status,
                    rx_ransom::scan::Status::Encrypted
                        | rx_ransom::scan::Status::PartiallyEncrypted
                )
            })
        });
        if files.is_empty() {
            return Err(
                "None of the selected files look encrypted, so there is nothing to salvage.".into(),
            );
        }
        let total = files.len() as u64;
        let mut results = Vec::new();
        for (i, p) in files.iter().enumerate() {
            emit(
                &app,
                Progress {
                    task: "salvage",
                    pos: i as u64,
                    total,
                    found: 0,
                    message: p.display().to_string(),
                },
            );
            let sub = out.join(p.file_name().unwrap_or_default());
            results.push(rx_ransom::salvage::salvage_file(p, &sub, 65536).map_err(err)?);
        }
        std::fs::create_dir_all(&out).map_err(err)?;
        let _ = std::fs::write(
            out.join("salvage-report.json"),
            serde_json::to_vec_pretty(&results).unwrap_or_default(),
        );
        Ok(results)
    })
    .await
}

#[derive(Serialize)]
struct KeystreamOutcome {
    keystream: rx_ransom::keystream::Keystream,
    key_len: usize,
    verified: usize,
    failed: usize,
    outputs: Vec<String>,
}

#[tauri::command]
async fn ransom_keystream(
    original: String,
    encrypted: String,
    apply_dir: Option<String>,
    out_dir: Option<String>,
) -> CmdResult<KeystreamOutcome> {
    use rx_ransom::keystream::{derive, verify, KeystreamKind};
    blocking(move || {
        let ks = derive(
            &std::fs::read(&original).map_err(err)?,
            &std::fs::read(&encrypted).map_err(err)?,
            0,
        );
        let mut o = KeystreamOutcome {
            key_len: ks.bytes.len(),
            keystream: ks.clone(),
            verified: 0,
            failed: 0,
            outputs: vec![],
        };
        let (Some(dir), Some(out)) = (apply_dir, out_dir) else {
            return Ok(o);
        };
        if ks.kind == KeystreamKind::NotEncrypted {
            return Ok(o);
        }
        let out = PathBuf::from(out);
        std::fs::create_dir_all(&out).map_err(err)?;
        let mut report = Report::new();
        for e in walkdir::WalkDir::new(&dir)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
        {
            let name = e.file_name().to_string_lossy().to_string();
            let (orig_ext, appended) = rx_ransom::scan::split_exts(&name);
            let Ok(data) = std::fs::read(e.path()) else {
                continue;
            };
            let dec = ks.apply(&data, 0, ks.kind == KeystreamKind::RepeatingKey);
            if !orig_ext.as_deref().is_some_and(|x| verify(x, &dec)) {
                o.failed += 1;
                continue;
            }
            let out_name = match &appended {
                Some(a) => name
                    .strip_suffix(&format!(".{a}"))
                    .unwrap_or(&name)
                    .to_string(),
                None => name.clone(),
            };
            std::fs::write(out.join(&out_name), &dec).map_err(err)?;
            report.items.push(RecoveredItem {
                output_path: out_name.clone(),
                source: e.path().display().to_string(),
                source_offset: None,
                length: dec.len() as u64,
                hashes: hash_bytes(&dec),
                method: Method::Decrypted {
                    decryptor: format!("keystream-{:?}", ks.kind),
                },
                ai_assisted: false,
            });
            o.outputs.push(out_name);
            o.verified += 1;
        }
        let _ = report.write_json(&out.join("diskwitness-report.json"));
        Ok(o)
    })
    .await
}

// ------------------------------------------------------------ filesystem undelete

/// Last filesystem scan, kept so the UI can ask for files by id.
type LastScan = Option<(String, Vec<rx_fs::undelete::Entry>)>;
#[derive(Default)]
struct FsState(Arc<std::sync::Mutex<LastScan>>);

#[tauri::command]
async fn fs_scan(
    app: AppHandle,
    c: State<'_, Cancel>,
    st: State<'_, FsState>,
    source: String,
    include_live: bool,
) -> CmdResult<rx_fs::undelete::ScanResult> {
    let flag = c.fresh();
    let store = st.0.clone();
    blocking(move || {
        let src = FileSource::open(&source).map_err(err)?;
        let opts = rx_fs::undelete::Options {
            include_live,
            cancel: Some(flag),
        };
        let mut th = Throttle::new();
        let mut r = rx_fs::undelete::scan_source(&src, &opts, &mut |phase, done, total| {
            if th.ready() {
                emit(
                    &app,
                    Progress {
                        task: "fs_scan",
                        pos: done,
                        total,
                        found: 0,
                        message: phase.to_string(),
                    },
                );
            }
        });
        *store.lock().unwrap() = Some((source, std::mem::take(&mut r.entries)));
        // Send the listing without cluster maps (kept server-side).
        r.entries = store.lock().unwrap().as_ref().unwrap().1.clone();
        Ok(r)
    })
    .await
}

#[derive(Serialize)]
struct FsRecoverSummary {
    out_dir: String,
    saved: usize,
    /// Of those saved, how many may not hold their old contents.
    unsure: usize,
    failed: Vec<String>,
    cancelled: bool,
}

fn safe_rel(path: &str) -> PathBuf {
    let mut p = PathBuf::new();
    for comp in path.split(['/', '\\']).filter(|c| !c.is_empty()) {
        let mut c: String = comp
            .chars()
            .map(|ch| {
                if "<>:\"|?*".contains(ch) || ch.is_control() {
                    '_'
                } else {
                    ch
                }
            })
            .collect();
        while c.ends_with(['.', ' ']) {
            c.pop();
        }
        if c.is_empty() {
            c = "_".into();
        }
        p.push(c);
    }
    p
}

#[tauri::command]
async fn fs_recover(
    app: AppHandle,
    c: State<'_, Cancel>,
    st: State<'_, FsState>,
    case: State<'_, CaseState>,
    ids: Vec<usize>,
    out_dir: String,
) -> CmdResult<FsRecoverSummary> {
    let flag = c.fresh();
    let store = st.0.clone();
    let case = case.0.clone();
    blocking(move || {
        let guard = store.lock().unwrap();
        let Some((source, entries)) = guard.as_ref() else {
            return Err("Scan a drive first.".into());
        };
        let out = PathBuf::from(&out_dir);
        guard_output(source, &out)?;
        case_log(
            &case,
            "file recovery started",
            &format!("{source}: {} file(s) selected", ids.len()),
        )?;
        std::fs::create_dir_all(&out).map_err(err)?;
        let src = FileSource::open(source).map_err(err)?;
        let multi = entries
            .iter()
            .map(|e| e.volume_offset)
            .collect::<std::collections::HashSet<_>>()
            .len()
            > 1;
        let mut report = Report::new();
        let mut unsure = 0;
        let mut failed = Vec::new();
        let total = ids.len() as u64;
        let mut th = Throttle::new();
        for (i, id) in ids.iter().enumerate() {
            if flag.load(Ordering::Relaxed) {
                break;
            }
            let Some(e) = entries.get(*id).filter(|e| !e.is_dir) else {
                continue;
            };
            if th.ready() {
                emit(
                    &app,
                    Progress {
                        task: "fs_recover",
                        pos: i as u64,
                        total,
                        found: report.items.len() as u64,
                        message: e.path.clone(),
                    },
                );
            }
            let mut rel = PathBuf::new();
            if multi {
                rel.push(format!("volume-{}", e.volume_offset));
            }
            // From a deleted shadow copy, and the space was used since.
            let sure = e.trust == rx_media::overlay::Trust::Good;
            if !sure {
                rel.push("not-certain");
            }
            rel.push(safe_rel(&e.path));
            let mut dest = out.join(&rel);
            let mut k = 1;
            while dest.exists() {
                dest = out.join(format!("{}.{k}", rel.display()));
                k += 1;
            }
            let res = (|| -> anyhow::Result<()> {
                if let Some(p) = dest.parent() {
                    std::fs::create_dir_all(p)?;
                }
                let mut w = std::io::BufWriter::new(std::fs::File::create(&dest)?);
                rx_fs::undelete::recover(&src, e, &mut w)?;
                std::io::Write::flush(&mut w)?;
                Ok(())
            })();
            match res {
                Ok(()) => {
                    unsure += !sure as usize;
                    let (hashes, length) = hash_file(&dest).map_err(err)?;
                    report.items.push(RecoveredItem {
                        output_path: dest.display().to_string(),
                        source: src.describe(),
                        source_offset: e.extents.first().map(|x| e.volume_offset + x.offset),
                        length,
                        hashes,
                        method: Method::Undeleted {
                            filesystem: e.fs.to_string(),
                            original_path: e.path.clone(),
                            intact_percent: e.intact_percent,
                        },
                        ai_assisted: false,
                    });
                }
                Err(x) => failed.push(format!("{}: {x:#}", e.path)),
            }
        }
        let rp = out.join("diskwitness-report.json");
        report.write_json(&rp).map_err(err)?;
        let (h, _) = hash_file(&rp).map_err(err)?;
        case_log(
            &case,
            "file recovery finished",
            &format!(
                "{} saved to {out_dir}, {} failed; report SHA-256 {}",
                report.items.len(),
                failed.len(),
                h.sha256
            ),
        )?;
        Ok(FsRecoverSummary {
            out_dir,
            saved: report.items.len(),
            unsure,
            failed,
            cancelled: flag.load(Ordering::Relaxed),
        })
    })
    .await
}

#[tauri::command]
async fn disk_health() -> CmdResult<Vec<rx_media::health::DiskHealth>> {
    blocking(|| Ok(rx_media::health::query())).await
}

// ------------------------------------------------- RAID and locked drives

#[derive(Serialize)]
struct RaidOption {
    config: rx_media::raid::RaidConfig,
    title: String,
    level: &'static str,
    layout: Option<&'static str>,
    size: u64,
    notes: Vec<String>,
}

#[derive(Serialize)]
struct RaidSearch {
    /// Settings came from the disks themselves, not from trying combinations.
    stored: bool,
    options: Vec<RaidOption>,
    problems: Vec<String>,
}

fn raid_option(
    config: rx_media::raid::RaidConfig,
    title: String,
    notes: Vec<String>,
) -> CmdResult<RaidOption> {
    use rx_media::raid::Level;
    Ok(RaidOption {
        size: config.open().map_err(err)?.size(),
        level: config.level.name(),
        layout: matches!(config.level, Level::R5 | Level::R6).then(|| config.layout.name()),
        config,
        title,
        notes,
    })
}

/// Work out how disks fit together as a RAID array. Read-only.
#[tauri::command]
async fn raid_find(
    app: AppHandle,
    c: State<'_, Cancel>,
    paths: Vec<String>,
    missing: usize,
    from_data: bool,
) -> CmdResult<RaidSearch> {
    let flag = c.fresh();
    blocking(move || {
        let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        let mut problems = Vec::new();
        if !from_data {
            let (found, p) = rx_fs::raidscan::find_md(&paths).map_err(err)?;
            problems = p;
            if !found.is_empty() || !problems.is_empty() {
                let options = found
                    .into_iter()
                    .map(|f| raid_option(f.config, f.name, f.notes))
                    .collect::<CmdResult<_>>()?;
                return Ok(RaidSearch {
                    stored: true,
                    options,
                    problems,
                });
            }
        }
        let mut th = Throttle::new();
        let g = rx_fs::raidscan::guess(&paths, missing, |pos, total| {
            if th.ready() {
                emit(
                    &app,
                    Progress {
                        task: "raid",
                        pos,
                        total,
                        found: 0,
                        message: String::new(),
                    },
                );
            }
            !flag.load(Ordering::Relaxed)
        })
        .map_err(err)?;
        Ok(RaidSearch {
            stored: false,
            options: g
                .into_iter()
                .map(|g| {
                    let t = g.config.level.name().to_string();
                    raid_option(g.config, t, vec![])
                })
                .collect::<CmdResult<_>>()?,
            problems,
        })
    })
    .await
}

/// Save an array description. It opens like a disk image afterwards.
#[tauri::command]
async fn raid_save(config: rx_media::raid::RaidConfig, out: String) -> CmdResult<()> {
    blocking(move || config.save(Path::new(&out)).map_err(err)).await
}

#[tauri::command]
async fn bitlocker_find(path: String) -> CmdResult<Vec<rx_crypt::Locked>> {
    blocking(move || rx_crypt::find(Path::new(&path)).map_err(err)).await
}

#[derive(Serialize)]
struct UnlockResult {
    offset: u64,
    error: Option<String>,
}

/// Unlock in memory, until the app closes. The secret is never stored, logged
/// or sent back to the page.
#[tauri::command]
async fn bitlocker_unlock(
    path: String,
    secret: String,
    key_file: Option<String>,
) -> CmdResult<Vec<UnlockResult>> {
    blocking(move || {
        let secret = match key_file {
            Some(f) => Some(rx_crypt::read_secret(std::fs::read(f).map_err(err)?)),
            None if secret.is_empty() => None,
            None => Some(rx_crypt::Secret::Text(secret)),
        };
        Ok(rx_crypt::unlock(Path::new(&path), secret.as_ref())
            .map_err(err)?
            .into_iter()
            .map(|(offset, r)| UnlockResult {
                offset,
                error: r.err().map(err),
            })
            .collect())
    })
    .await
}

/// Shadow copies on a drive or in an image, read without Windows.
#[tauri::command]
async fn snapshots_in(path: String) -> CmdResult<Vec<rx_fs::vss::Snapshot>> {
    blocking(move || rx_fs::vss::list(Path::new(&path)).map_err(err)).await
}

/// Look for deleted shadow copies as well. Reads the whole drive once.
#[tauri::command]
async fn snapshots_search(app: AppHandle, path: String) -> CmdResult<Vec<rx_fs::vss::Snapshot>> {
    blocking(move || {
        let path = Path::new(&path);
        let mut th = Throttle::new();
        rx_fs::vss::search(path, &mut |pos, total| {
            if th.ready() {
                emit(
                    &app,
                    Progress {
                        task: "snapshots",
                        pos,
                        total,
                        found: 0,
                        message: String::new(),
                    },
                );
            }
        })
        .map_err(err)?;
        rx_fs::vss::list(path).map_err(err)
    })
    .await
}

/// Show the drive as it was in a shadow copy; no number: as it is now.
#[tauri::command]
async fn snapshot_show(path: String, number: Option<usize>) -> CmdResult<()> {
    blocking(move || {
        let path = Path::new(&path);
        match number {
            Some(n) => rx_fs::vss::show(path, n).map(|_| ()).map_err(err),
            None => {
                rx_fs::vss::hide(path);
                Ok(())
            }
        }
    })
    .await
}

#[tauri::command]
fn bitlocker_lock(path: String) -> usize {
    rx_media::overlay::detach(Path::new(&path))
}

// ------------------------------------------------------------ safe repair

#[tauri::command]
async fn repair_check(source: String) -> CmdResult<Vec<rx_repair::Plan>> {
    blocking(move || {
        let src = FileSource::open_raw(&source).map_err(err)?;
        Ok(rx_repair::diagnose(&src))
    })
    .await
}

#[derive(Serialize)]
struct RepairDone {
    id: String,
    title: String,
    journal: Option<String>,
    error: Option<String>,
}

#[tauri::command]
async fn repair_apply(
    source: String,
    ids: Vec<String>,
    journal_dir: String,
) -> CmdResult<Vec<RepairDone>> {
    blocking(move || {
        let dir = PathBuf::from(&journal_dir);
        guard_output(&source, &dir)?;
        let plans = rx_repair::diagnose(&FileSource::open_raw(&source).map_err(err)?);
        let mut out = Vec::new();
        for id in ids {
            let Some(p) = plans.iter().find(|p| p.id == id) else {
                out.push(RepairDone {
                    id: id.clone(),
                    title: id,
                    journal: None,
                    error: Some(
                        "No longer needed or no longer possible; check the drive again.".into(),
                    ),
                });
                continue;
            };
            let r = rx_repair::apply(&source, p, &dir);
            out.push(RepairDone {
                id: p.id.clone(),
                title: p.title.clone(),
                journal: r.as_ref().ok().map(|j| j.display().to_string()),
                error: r.err().map(err),
            });
        }
        Ok(out)
    })
    .await
}

/// Does a USB stick or card have the size it claims? Writes test blocks and
/// puts the original contents back.
#[tauri::command]
async fn capacity_test(
    app: AppHandle,
    c: State<'_, Cancel>,
    source: String,
    journal_dir: String,
) -> CmdResult<rx_repair::capacity::Capacity> {
    let flag = c.fresh();
    blocking(move || {
        let dir = PathBuf::from(&journal_dir);
        guard_output(&source, &dir)?;
        rx_repair::capacity::test(
            &source,
            &dir,
            |pos, total| {
                emit(
                    &app,
                    Progress {
                        task: "capacity",
                        pos,
                        total,
                        found: 0,
                        message: String::new(),
                    },
                )
            },
            &flag,
        )
        .map_err(|e| format!("{e:#}"))
    })
    .await
}

/// Preview of putting lost partitions back. Read-only.
#[tauri::command]
async fn partitions_plan(source: String, offsets: Vec<u64>) -> CmdResult<rx_repair::Plan> {
    blocking(move || {
        let src = FileSource::open_raw(&source).map_err(err)?;
        rx_repair::lost::plan(&src, &offsets).map_err(err)
    })
    .await
}

/// Put lost partitions back. Returns the undo journal's path.
#[tauri::command]
async fn partitions_restore(
    source: String,
    offsets: Vec<u64>,
    journal_dir: String,
) -> CmdResult<String> {
    blocking(move || {
        let dir = PathBuf::from(&journal_dir);
        guard_output(&source, &dir)?;
        let src = FileSource::open_raw(&source).map_err(err)?;
        let plan = rx_repair::lost::plan(&src, &offsets).map_err(err)?;
        drop(src);
        let journal = rx_repair::apply(&source, &plan, &dir).map_err(err)?;
        Ok(journal.display().to_string())
    })
    .await
}

#[derive(Serialize)]
struct JournalInfo {
    /// A change to partitions, which can also be finished if it was interrupted.
    change: bool,
    title: String,
    target: String,
    state: String,
    created_unix: u64,
    ranges: usize,
}

#[tauri::command]
async fn repair_journal(path: String) -> CmdResult<JournalInfo> {
    blocking(move || {
        let file = Path::new(&path);
        if rx_repair::change::is_journal(file) {
            let j = rx_repair::change::Log::open(file).map_err(|e| format!("{e:#}"))?;
            return Ok(JournalInfo {
                change: true,
                title: j.head.change.title.clone(),
                target: j.head.target.clone(),
                state: j.state().into(),
                created_unix: j.head.created_unix,
                ranges: 0,
            });
        }
        let j = rx_repair::load_journal(file).map_err(err)?;
        Ok(JournalInfo {
            change: false,
            title: j.title,
            target: j.target,
            state: j.state,
            created_unix: j.created_unix,
            ranges: j.writes.len(),
        })
    })
    .await
}

#[tauri::command]
async fn repair_undo(path: String) -> CmdResult<rx_repair::UndoReport> {
    blocking(move || rx_repair::undo(Path::new(&path), None).map_err(err)).await
}

// ------------------------------------------------------------ change partitions

/// The change last shown to the user. Only that one can be carried out.
#[derive(Default)]
struct ShownChange(Arc<std::sync::Mutex<Option<PlannedChange>>>);

struct PlannedChange {
    source: String,
    op: rx_repair::partition::Op,
    change: rx_repair::change::Change,
}

#[derive(Serialize)]
struct ChangeView {
    title: String,
    steps: Vec<String>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct ChangeDone {
    journal: String,
    /// The system still uses the old partition table.
    restart: bool,
}

impl From<rx_repair::change::Outcome> for ChangeDone {
    fn from(o: rx_repair::change::Outcome) -> Self {
        ChangeDone {
            journal: o.journal.display().to_string(),
            restart: o.restart,
        }
    }
}

fn change_progress(app: &AppHandle) -> impl FnMut(u64, u64) + '_ {
    let mut th = Throttle::new();
    move |pos, total| {
        if th.ready() || pos == total {
            emit(
                app,
                Progress {
                    task: "change",
                    pos,
                    total,
                    found: 0,
                    message: "Copying the partition and checking each piece".into(),
                },
            );
        }
    }
}

/// Work out a change to a drive's partitions. Nothing is written.
#[tauri::command]
async fn change_preview(
    shown: State<'_, ShownChange>,
    source: String,
    kind: String,
    partition: usize,
    value: String,
) -> CmdResult<ChangeView> {
    use rx_repair::partition::{parse_size, preview, Op, Size};
    let shown = shown.0.clone();
    blocking(move || {
        *shown.lock().unwrap() = None;
        let op = match kind.as_str() {
            "gpt" => Op::ToGpt,
            "mbr" => Op::ToMbr,
            "resize" => Op::Resize {
                index: partition,
                size: match value.trim() {
                    "max" => Size::Max,
                    "min" => Size::Min,
                    v => Size::Bytes(parse_size(v).map_err(err)?),
                },
            },
            "move" => Op::Move {
                index: partition,
                to: parse_size(&value).map_err(err)?,
            },
            _ => return Err("unknown change".into()),
        };
        let change = preview(&source, &op).map_err(|e| format!("{e:#}"))?;
        let view = ChangeView {
            title: change.title.clone(),
            steps: change.steps.clone(),
            warnings: change.warnings.clone(),
        };
        *shown.lock().unwrap() = Some(PlannedChange { source, op, change });
        Ok(view)
    })
    .await
}

/// Carry out the change that was shown.
#[tauri::command]
async fn change_apply(
    app: AppHandle,
    shown: State<'_, ShownChange>,
    case: State<'_, CaseState>,
    source: String,
    journal_dir: String,
) -> CmdResult<ChangeDone> {
    let plan = shown.0.lock().unwrap().take();
    let case = case.0.clone();
    blocking(move || {
        let p = plan
            .filter(|p| p.source == source)
            .ok_or("Look at the change again before it is made.")?;
        let dir = PathBuf::from(&journal_dir);
        guard_output(&source, &dir)?;
        let what = format!("{} on {source}", p.change.title);
        logged(
            &case,
            "partition change",
            &what,
            || {
                let mut say = change_progress(&app);
                rx_repair::partition::apply(&source, &p.op, &p.change, &dir, &mut say)
                    .map(ChangeDone::from)
                    .map_err(|e| format!("{e:#}"))
            },
            |d| format!("done; undo journal {}", d.journal),
        )
    })
    .await
}

/// Finish an interrupted change, or take one back.
#[tauri::command]
async fn change_continue(
    app: AppHandle,
    case: State<'_, CaseState>,
    path: String,
    undo: bool,
) -> CmdResult<ChangeDone> {
    use rx_repair::change::{resume, undo as take_back};
    let case = case.0.clone();
    blocking(move || {
        let action = if undo {
            "undo of a partition change"
        } else {
            "finishing a partition change"
        };
        logged(
            &case,
            action,
            &path,
            || {
                let mut say = change_progress(&app);
                let journal = Path::new(&path);
                let r = if undo {
                    take_back(journal, None, &mut say)
                } else {
                    resume(journal, None, &mut say)
                };
                r.map(ChangeDone::from).map_err(|e| format!("{e:#}"))
            },
            |_| "done".into(),
        )
    })
    .await
}

// ------------------------------------------------------------ evidence tools

/// The open case, if any. Work done while it is open is written to its log.
#[derive(Default)]
struct CaseState(Arc<std::sync::Mutex<Option<PathBuf>>>);

type OpenCase = Arc<std::sync::Mutex<Option<PathBuf>>>;

/// Log to the open case. A failure is an error: unlogged work must not look logged.
fn case_log(st: &OpenCase, action: &str, detail: &str) -> CmdResult<()> {
    let dir = st.lock().unwrap().clone();
    if let Some(d) = dir {
        rx_forensic::case::Case::open(&d)
            .and_then(|c| c.log(action, detail))
            .map_err(|e| format!("Could not write to the case log: {e:#}"))?;
    }
    Ok(())
}

/// Log the start of a job, run it, then log its result or error.
fn logged<T>(
    st: &OpenCase,
    action: &str,
    detail: &str,
    job: impl FnOnce() -> CmdResult<T>,
    summary: impl FnOnce(&T) -> String,
) -> CmdResult<T> {
    case_log(st, &format!("{action} started"), detail)?;
    let r = job();
    match &r {
        Ok(v) => case_log(st, &format!("{action} finished"), &summary(v))?,
        Err(e) => case_log(st, &format!("{action} failed"), e)?,
    }
    r
}

#[derive(Serialize)]
struct CaseView {
    dir: String,
    details: rx_forensic::case::Details,
    events: Vec<rx_forensic::case::Event>,
    seal: String,
    problem: Option<String>,
}

fn case_view(dir: &Path) -> CmdResult<CaseView> {
    let c = rx_forensic::case::Case::open(dir).map_err(err)?;
    let k = c.check();
    Ok(CaseView {
        dir: dir.display().to_string(),
        events: c.events().unwrap_or_default(),
        details: c.details,
        seal: k.seal,
        problem: k.problem,
    })
}

#[tauri::command]
async fn case_new(
    st: State<'_, CaseState>,
    dir: String,
    details: rx_forensic::case::Details,
) -> CmdResult<CaseView> {
    let st = st.0.clone();
    blocking(move || {
        let dir = PathBuf::from(dir);
        rx_forensic::case::Case::create(&dir, details).map_err(err)?;
        *st.lock().unwrap() = Some(dir.clone());
        case_view(&dir)
    })
    .await
}

#[tauri::command]
async fn case_open(st: State<'_, CaseState>, dir: String) -> CmdResult<CaseView> {
    let st = st.0.clone();
    blocking(move || {
        let dir = PathBuf::from(dir);
        let v = case_view(&dir)?;
        *st.lock().unwrap() = Some(dir);
        Ok(v)
    })
    .await
}

#[tauri::command]
fn case_close(st: State<'_, CaseState>) {
    *st.0.lock().unwrap() = None;
}

#[tauri::command]
async fn case_current(st: State<'_, CaseState>) -> CmdResult<Option<CaseView>> {
    let dir = st.0.lock().unwrap().clone();
    dir.map(|d| case_view(&d)).transpose()
}

#[tauri::command]
async fn case_note(st: State<'_, CaseState>, text: String) -> CmdResult<()> {
    if st.0.lock().unwrap().is_none() {
        return Err("Open a case first.".into());
    }
    case_log(&st.0, "note", &text)
}

#[tauri::command]
async fn case_report(st: State<'_, CaseState>, out: String) -> CmdResult<()> {
    let dir = st.0.lock().unwrap().clone().ok_or("Open a case first.")?;
    let c = rx_forensic::case::Case::open(&dir).map_err(err)?;
    std::fs::write(&out, c.report_html().map_err(err)?).map_err(err)
}

/// A (stage, done, total) callback that feeds the UI and reports Stop.
fn reporter(
    app: AppHandle,
    flag: Arc<AtomicBool>,
    task: &'static str,
) -> impl FnMut(&str, u64, u64) -> bool {
    let mut th = Throttle::new();
    move |stage, pos, total| {
        if th.ready() {
            emit(
                &app,
                Progress {
                    task,
                    pos,
                    total,
                    found: 0,
                    message: stage.to_string(),
                },
            );
        }
        !flag.load(Ordering::Relaxed)
    }
}

fn list_all(
    src: &FileSource,
    flag: Arc<AtomicBool>,
    report: &mut impl FnMut(&str, u64, u64) -> bool,
) -> rx_fs::undelete::ScanResult {
    let opts = rx_fs::undelete::Options {
        include_live: true,
        cancel: Some(flag),
    };
    rx_fs::undelete::scan_source(src, &opts, &mut |s, d, t| {
        report(s, d, t);
    })
}

/// Save a result file and return a line describing it for the log.
fn save_csv(
    out: &str,
    write: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> std::io::Result<()>,
) -> CmdResult<String> {
    let mut w = std::io::BufWriter::new(std::fs::File::create(out).map_err(err)?);
    write(&mut w).map_err(err)?;
    std::io::Write::flush(&mut w).map_err(err)?;
    drop(w);
    let (h, _) = hash_file(Path::new(out)).map_err(err)?;
    Ok(format!("; saved {out}, SHA-256 {}", h.sha256))
}

#[derive(Serialize)]
struct EvidenceReport {
    info: rx_media::ewf::EwfInfo,
    size: u64,
    result: rx_media::ewf::Verification,
}

#[tauri::command]
async fn evidence_verify(
    app: AppHandle,
    c: State<'_, Cancel>,
    st: State<'_, CaseState>,
    source: String,
) -> CmdResult<EvidenceReport> {
    let (flag, st) = (c.fresh(), st.0.clone());
    blocking(move || {
        let mut rep = reporter(app, flag, "evidence");
        let job = || {
            let src = FileSource::open(&source).map_err(err)?;
            let e = src.evidence().ok_or("This is not an E01 evidence image.")?;
            Ok(EvidenceReport {
                info: e.info.clone(),
                size: e.size(),
                result: e.verify(|d, t| {
                    rep("Checking", d, t);
                }),
            })
        };
        logged(&st, "evidence check", &source, job, |r| {
            format!(
                "MD5 {} SHA-1 {}: {}",
                r.result.md5,
                r.result.sha1,
                match r.result.matches {
                    Some(true) => "matches the stored hashes",
                    Some(false) => "DOES NOT MATCH the stored hashes",
                    None => "no stored hash to compare with",
                }
            )
        })
    })
    .await
}

#[tauri::command]
async fn evidence_search(
    app: AppHandle,
    c: State<'_, Cancel>,
    st: State<'_, CaseState>,
    source: String,
    words: Vec<String>,
    inside: bool,
    out: Option<String>,
) -> CmdResult<rx_forensic::search::Found> {
    let (flag, st) = (c.fresh(), st.0.clone());
    blocking(move || {
        if let Some(o) = &out {
            guard_output(&source, Path::new(o))?;
        }
        let mut saved = String::new();
        let detail = format!("{source}: {words:?}");
        let mut rep = reporter(app, flag.clone(), "evidence");
        let job = || {
            let src = FileSource::open(&source).map_err(err)?;
            let r = list_all(&src, flag.clone(), &mut rep);
            let mut f = rx_forensic::search::search(&src, &words, &r.entries, 5000, |d, t| {
                rep("Searching", d, t)
            })
            .map_err(err)?;
            if inside && !f.truncated && !flag.load(Ordering::Relaxed) {
                let e = &r.entries;
                rx_forensic::search::documents(&src, &words, e, 5000, &mut f, |d, t| {
                    rep("Opening documents", d, t)
                })
                .map_err(err)?;
            }
            if let Some(o) = &out {
                saved = save_csv(o, |w| rx_forensic::search::write_csv(&f, w))?;
            }
            Ok((f, saved))
        };
        let stopped = flag.clone();
        logged(&st, "keyword search", &detail, job, |(f, saved)| {
            format!(
                "{} match(es){}{}{saved}",
                f.hits.len(),
                if f.truncated {
                    ", stopped at the limit"
                } else {
                    ""
                },
                if stopped.load(Ordering::Relaxed) {
                    ", stopped early by the user"
                } else {
                    ""
                },
            )
        })
        .map(|r| r.0)
    })
    .await
}

#[derive(Serialize)]
struct TimelineRow {
    time: i64,
    what: &'static str,
    path: String,
    size: u64,
    deleted: bool,
    fs: &'static str,
}

#[derive(Serialize)]
struct TimelineView {
    total: usize,
    /// The newest events; the saved CSV holds all of them.
    rows: Vec<TimelineRow>,
    cancelled: bool,
}

#[tauri::command]
async fn evidence_timeline(
    app: AppHandle,
    c: State<'_, Cancel>,
    st: State<'_, CaseState>,
    source: String,
    from: Option<String>,
    to: Option<String>,
    out: Option<String>,
) -> CmdResult<TimelineView> {
    let (flag, st) = (c.fresh(), st.0.clone());
    blocking(move || {
        use rx_forensic::timeline::{build, parse_day, write_csv};
        if let Some(o) = &out {
            guard_output(&source, Path::new(o))?;
        }
        let day = |s: &Option<String>| match s.as_deref() {
            None | Some("") => Ok(None),
            Some(d) => parse_day(d)
                .map(Some)
                .ok_or(format!("{d} is not a valid date")),
        };
        let (a, b) = (day(&from)?, day(&to)?.map(|t| t + 86399));
        let mut rep = reporter(app, flag.clone(), "evidence");
        let job = || {
            let src = FileSource::open(&source).map_err(err)?;
            let r = list_all(&src, flag.clone(), &mut rep);
            if r.volumes.is_empty() {
                return Err("No supported filesystem found.".to_string());
            }
            let ev = build(&r.entries, a, b);
            let saved = match &out {
                Some(o) => save_csv(o, |w| write_csv(&ev, w))?,
                None => String::new(),
            };
            let rows = ev
                .iter()
                .rev()
                .take(2000)
                .map(|e| TimelineRow {
                    time: e.time,
                    what: e.what,
                    path: e.path.to_string(),
                    size: e.size,
                    deleted: e.deleted,
                    fs: e.fs,
                })
                .collect();
            Ok((
                TimelineView {
                    total: ev.len(),
                    rows,
                    cancelled: r.cancelled,
                },
                saved,
            ))
        };
        logged(&st, "timeline", &source, job, |(t, saved)| {
            format!("{} events{saved}", t.total)
        })
        .map(|r| r.0)
    })
    .await
}

#[tauri::command]
async fn evidence_hashes(
    app: AppHandle,
    c: State<'_, Cancel>,
    st: State<'_, CaseState>,
    source: String,
    flag_list: Option<String>,
    ignore_list: Option<String>,
    out: Option<String>,
) -> CmdResult<rx_forensic::hashset::Checked> {
    let (flag, st) = (c.fresh(), st.0.clone());
    blocking(move || {
        use rx_forensic::hashset::{check, write_csv, HashSetList};
        let load = |p: &Option<String>| {
            p.as_ref()
                .map(|p| HashSetList::load(Path::new(p)))
                .transpose()
                .map_err(err)
        };
        let (bad, good) = (load(&flag_list)?, load(&ignore_list)?);
        if bad.is_none() && good.is_none() {
            return Err("Choose at least one hash list.".into());
        }
        if let Some(o) = &out {
            guard_output(&source, Path::new(o))?;
        }
        let rep = reporter(app, flag, "evidence");
        let detail = format!("{source}; flag list {flag_list:?}; known-good list {ignore_list:?}");
        let job = || {
            let r = check(Path::new(&source), bad.as_ref(), good.as_ref(), rep).map_err(err)?;
            let saved = match &out {
                Some(o) => save_csv(o, |w| write_csv(&r, w))?,
                None => String::new(),
            };
            Ok((r, saved))
        };
        logged(&st, "hash check", &detail, job, |(r, saved)| {
            format!(
                "{} flagged, {} unknown, {} known-good, {} unreadable{}{saved}",
                r.flagged,
                r.rows.len() - r.flagged,
                r.known,
                r.failed.len(),
                if r.cancelled {
                    ", stopped early by the user"
                } else {
                    ""
                },
            )
        })
        .map(|mut r| {
            r.0.rows.truncate(3000);
            r.0
        })
    })
    .await
}

// ------------------------------------------------------------------ upkeep

fn tidy_progress(app: AppHandle, task: &'static str) -> impl FnMut(rx_tidy::dupes::Progress) {
    let mut th = Throttle::new();
    move |p| {
        if th.ready() {
            emit(
                &app,
                Progress {
                    task,
                    pos: p.done,
                    total: p.total,
                    found: 0,
                    message: format!("{}|{}", p.stage, p.path.display()),
                },
            );
        }
    }
}

#[tauri::command]
async fn dupes_find(
    app: AppHandle,
    c: State<'_, Cancel>,
    folders: Vec<PathBuf>,
    min_size: u64,
) -> CmdResult<rx_tidy::dupes::Found> {
    let flag = c.fresh();
    blocking(move || {
        rx_tidy::dupes::find(&folders, min_size, &flag, tidy_progress(app, "dupes")).map_err(err)
    })
    .await
}

#[tauri::command]
async fn dupes_remove(
    app: AppHandle,
    c: State<'_, Cancel>,
    jobs: Vec<rx_tidy::dupes::Removal>,
) -> CmdResult<rx_tidy::dupes::Removed> {
    let flag = c.fresh();
    blocking(move || rx_tidy::dupes::remove(&jobs, &flag, tidy_progress(app, "dupes")).map_err(err))
        .await
}

#[tauri::command]
async fn startup_list() -> CmdResult<rx_tidy::startup::Listing> {
    blocking(|| rx_tidy::startup::list().map_err(err)).await
}

#[tauri::command]
async fn startup_set(id: String, mode: String) -> CmdResult<rx_tidy::startup::Item> {
    blocking(move || rx_tidy::startup::set(&id, &mode).map_err(err)).await
}

/// macOS keeps login items for itself; this opens the page that changes them.
#[tauri::command]
fn open_login_items() -> CmdResult<()> {
    std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.LoginItems-Settings.extension")
        .spawn()
        .map(|_| ())
        .map_err(err)
}

#[derive(Serialize)]
struct BootView {
    #[serde(flatten)]
    install: rx_tidy::boot::Install,
    steps: Vec<rx_tidy::boot::Step>,
}

#[derive(Serialize)]
struct BootCheck {
    installs: Vec<BootView>,
    locked: Vec<String>,
}

#[tauri::command]
async fn boot_check() -> CmdResult<BootCheck> {
    blocking(|| {
        let c = rx_tidy::boot::check().map_err(err)?;
        Ok(BootCheck {
            installs: c
                .installs
                .into_iter()
                .map(|install| BootView {
                    steps: rx_tidy::boot::steps(&install),
                    install,
                })
                .collect(),
            locked: c.locked,
        })
    })
    .await
}

#[tauri::command]
async fn boot_run(
    app: AppHandle,
    letter: String,
    fix: rx_tidy::boot::Fix,
) -> CmdResult<rx_tidy::boot::Outcome> {
    blocking(move || {
        rx_tidy::boot::run(&letter, fix, |l| {
            emit(
                &app,
                Progress {
                    task: "boot",
                    pos: 0,
                    total: 0,
                    found: 0,
                    message: l.into(),
                },
            )
        })
        .map_err(err)
    })
    .await
}

#[tauri::command]
fn boot_sheet(out: Option<PathBuf>) -> CmdResult<&'static str> {
    let text = rx_tidy::boot::recovery_sheet();
    if let Some(p) = out {
        std::fs::write(p, text.replace('\n', "\r\n")).map_err(err)?;
    }
    Ok(text)
}

#[tauri::command]
async fn boot_ask(
    app: AppHandle,
    c: State<'_, Cancel>,
    ai: State<'_, AiState>,
    letter: String,
    question: String,
) -> CmdResult<rx_ai::BootAdvice> {
    with_ai(app, c, ai, move |h, stop, rep| {
        rep("Thinking", 0, 0);
        let c = rx_tidy::boot::check()?;
        let i = c
            .installs
            .iter()
            .find(|i| i.letter == letter)
            .ok_or_else(|| anyhow::anyhow!("that Windows is no longer there"))?;
        let commands: Vec<_> = rx_tidy::boot::steps(i)
            .iter()
            .map(|s| (s.fix.id().to_string(), s.about.to_string()))
            .collect();
        h.boot_help(&rx_tidy::boot::facts(i), &question, &commands, stop)
    })
    .await
}

// ------------------------------------------------------------------ AI helper

/// The engine, started at the first question and kept until the app closes.
#[derive(Default)]
struct AiState(Arc<std::sync::Mutex<Option<rx_ai::Helper>>>);

#[derive(Serialize)]
struct AiStatus {
    supported: bool,
    ready: bool,
    folder: String,
    missing: u64,
}

#[tauri::command]
fn ai_status() -> CmdResult<AiStatus> {
    let dir = rx_ai::setup::folder().map_err(err)?;
    Ok(AiStatus {
        supported: rx_ai::setup::engine().is_some(),
        ready: rx_ai::setup::ready(&dir),
        missing: rx_ai::setup::missing(&dir),
        folder: dir.display().to_string(),
    })
}

#[tauri::command]
async fn ai_setup(app: AppHandle, c: State<'_, Cancel>, folder: String) -> CmdResult<()> {
    let flag = c.fresh();
    blocking(move || {
        rx_ai::setup::install(Path::new(&folder), reporter(app, flag, "ai")).map_err(err)
    })
    .await
}

/// Run a job with the engine, starting it first if needed.
async fn with_ai<T: Send + 'static>(
    app: AppHandle,
    c: State<'_, Cancel>,
    ai: State<'_, AiState>,
    job: impl FnOnce(&rx_ai::Helper, &AtomicBool, &mut dyn FnMut(&str, u64, u64)) -> anyhow::Result<T>
        + Send
        + 'static,
) -> CmdResult<T> {
    let (flag, ai) = (c.fresh(), ai.0.clone());
    blocking(move || {
        let mut rep = reporter(app, flag.clone(), "ai");
        let mut slot = ai.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_mut().is_none_or(|h| !h.running()) {
            rep("Starting the AI helper", 0, 0);
            let dir = rx_ai::setup::folder().map_err(err)?;
            *slot = Some(rx_ai::Helper::start(&dir, &flag).map_err(err)?);
        }
        let helper = slot.as_ref().ok_or("the AI helper did not start")?;
        job(helper, &flag, &mut |s, d, t| {
            rep(s, d, t);
        })
        .map_err(err)
    })
    .await
}

#[tauri::command]
async fn ai_ask(
    app: AppHandle,
    c: State<'_, Cancel>,
    ai: State<'_, AiState>,
    facts: String,
    question: String,
) -> CmdResult<rx_ai::Advice> {
    with_ai(app, c, ai, move |h, stop, rep| {
        rep("Thinking", 0, 0);
        h.explain(&facts, &question, stop)
    })
    .await
}

#[tauri::command]
async fn ai_sort(
    app: AppHandle,
    c: State<'_, Cancel>,
    ai: State<'_, AiState>,
    folder: String,
) -> CmdResult<rx_ai::SortedFolder> {
    with_ai(app, c, ai, move |h, stop, rep| {
        h.sort(Path::new(&folder), stop, rep)
    })
    .await
}

#[tauri::command]
async fn ai_find(
    app: AppHandle,
    c: State<'_, Cancel>,
    ai: State<'_, AiState>,
    files: Vec<rx_ai::Sorted>,
    wanted: String,
) -> CmdResult<Vec<usize>> {
    with_ai(app, c, ai, move |h, stop, rep| {
        h.find(&files, &wanted, stop, |d, t| rep("Searching", d, t))
    })
    .await
}

#[derive(Serialize)]
struct ActivityView {
    total: usize,
    /// Items of each kind, in the order they were asked for.
    counts: Vec<(rx_forensic::activity::Kind, usize)>,
    /// The newest items; the saved CSV holds all of them.
    rows: Vec<rx_forensic::activity::Item>,
    failed: Vec<String>,
    cancelled: bool,
}

#[tauri::command]
async fn evidence_activity(
    app: AppHandle,
    c: State<'_, Cancel>,
    st: State<'_, CaseState>,
    source: String,
    kinds: Vec<rx_forensic::activity::Kind>,
    out: Option<String>,
) -> CmdResult<ActivityView> {
    let (flag, st) = (c.fresh(), st.0.clone());
    blocking(move || {
        use rx_forensic::activity::{collect, write_csv};
        if let Some(o) = &out {
            guard_output(&source, Path::new(o))?;
        }
        let rep = reporter(app, flag, "evidence");
        let job = || {
            let mut f = collect(Path::new(&source), &kinds, rep).map_err(err)?;
            let saved = match &out {
                Some(o) => save_csv(o, |w| write_csv(&f, w))?,
                None => String::new(),
            };
            let count = |k| f.items.iter().filter(|i| i.kind == k).count();
            let counts = kinds.iter().map(|&k| (k, count(k))).collect();
            let total = f.items.len();
            f.items.truncate(3000);
            Ok((
                ActivityView {
                    total,
                    counts,
                    rows: f.items,
                    failed: f.failed,
                    cancelled: f.cancelled,
                },
                saved,
            ))
        };
        logged(&st, "activity traces", &source, job, |(r, saved)| {
            format!(
                "{} item(s), {} trace(s) not readable{}{saved}",
                r.total,
                r.failed.len(),
                if r.cancelled {
                    ", stopped early by the user"
                } else {
                    ""
                },
            )
        })
        .map(|r| r.0)
    })
    .await
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Cancel::default())
        .manage(FsState::default())
        .manage(CaseState::default())
        .manage(ShownChange::default())
        .manage(AiState::default())
        .invoke_handler(tauri::generate_handler![
            system_info,
            list_sources,
            open_path,
            open_url,
            relaunch_admin,
            cancel,
            disk_info,
            read_hex,
            find_partitions,
            list_carvers,
            start_carve,
            start_image,
            tape_drives,
            tape_read,
            vm_apps,
            vm_check,
            vm_convert,
            vm_attach,
            surface_scan,
            recycle_scan,
            recycle_restore,
            ransom_scan,
            shadows_list,
            shadows_copy,
            ransom_salvage,
            ransom_keystream,
            fs_scan,
            fs_recover,
            disk_health,
            raid_find,
            raid_save,
            bitlocker_find,
            bitlocker_unlock,
            bitlocker_lock,
            snapshots_in,
            snapshots_search,
            snapshot_show,
            repair_check,
            repair_apply,
            capacity_test,
            partitions_plan,
            partitions_restore,
            repair_journal,
            repair_undo,
            change_preview,
            change_apply,
            change_continue,
            case_new,
            case_open,
            case_close,
            case_current,
            case_note,
            case_report,
            evidence_verify,
            evidence_search,
            evidence_timeline,
            evidence_hashes,
            evidence_activity,
            dupes_find,
            dupes_remove,
            startup_list,
            startup_set,
            open_login_items,
            boot_check,
            boot_run,
            boot_sheet,
            boot_ask,
            ai_status,
            ai_setup,
            ai_ask,
            ai_sort,
            ai_find,
        ])
        .build(tauri::generate_context!())
        .expect("error while starting DiskWitness")
        .run(|app, event| {
            // The AI engine is a program of its own; do not leave it behind.
            if let tauri::RunEvent::Exit = event {
                app.state::<AiState>().0.lock().unwrap().take();
            }
        });
}
