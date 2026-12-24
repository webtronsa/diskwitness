//! Disk health: SMART and reliability counters, summarised into a verdict
//! that tells the user whether to image the disk before anything else.
//!
//! * Windows: `Get-PhysicalDisk` and `Get-StorageReliabilityCounter`
//!   (the counters need an elevated process).
//! * macOS / Linux: `smartctl -j` from smartmontools, when installed.
//!
//! Read-only: these tools only query the drive.

use serde::Serialize;
use serde_json::Value;
use std::process::Command;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Good,
    Unknown,
    Caution,
    Failing,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DiskHealth {
    /// Path DiskWitness can open (`\\.\PhysicalDrive0`, `/dev/disk0`…).
    pub device: String,
    pub model: String,
    pub serial: String,
    pub media: String,
    pub bus: String,
    pub size: u64,
    /// What the drive or OS reports (Healthy, PASSED…).
    pub reported: String,
    pub temperature_c: Option<i64>,
    pub power_on_hours: Option<i64>,
    /// SSD wear in percent of rated life used.
    pub wear_percent: Option<i64>,
    pub reallocated_sectors: Option<i64>,
    pub pending_sectors: Option<i64>,
    pub uncorrectable_errors: Option<i64>,
    pub verdict: Option<Verdict>,
    pub reasons: Vec<String>,
    /// Which tool supplied the data.
    pub source: String,
}

impl DiskHealth {
    /// Turn raw counters into a verdict and plain-language reasons.
    pub fn assess(&mut self) {
        let mut v = Verdict::Good;
        let mut why = Vec::new();
        let mut raise = |level: Verdict, msg: String, why: &mut Vec<String>| {
            v = v.max(level);
            why.push(msg);
        };
        let rep = self.reported.to_ascii_lowercase();
        if rep.contains("unhealthy") || rep.contains("fail") {
            raise(
                Verdict::Failing,
                format!("The drive reports \"{}\".", self.reported),
                &mut why,
            );
        } else if rep.contains("warning") {
            raise(
                Verdict::Caution,
                format!("The drive reports \"{}\".", self.reported),
                &mut why,
            );
        }
        if let Some(n) = self.pending_sectors.filter(|&n| n > 0) {
            raise(
                Verdict::Failing,
                format!("{n} sector(s) are waiting to be remapped (unstable)."),
                &mut why,
            );
        }
        if let Some(n) = self.reallocated_sectors.filter(|&n| n > 0) {
            let level = if n > 50 {
                Verdict::Failing
            } else {
                Verdict::Caution
            };
            raise(
                level,
                format!("{n} sector(s) have already been remapped."),
                &mut why,
            );
        }
        if let Some(n) = self.uncorrectable_errors.filter(|&n| n > 0) {
            raise(
                Verdict::Caution,
                format!("{n} uncorrectable read/write error(s) recorded."),
                &mut why,
            );
        }
        if let Some(w) = self.wear_percent.filter(|&w| w >= 80) {
            let level = if w >= 100 {
                Verdict::Failing
            } else {
                Verdict::Caution
            };
            raise(
                level,
                format!("SSD has used {w}% of its rated write life."),
                &mut why,
            );
        }
        if let Some(t) = self.temperature_c.filter(|&t| t >= 60) {
            raise(
                Verdict::Caution,
                format!("Running hot at {t} °C."),
                &mut why,
            );
        }
        let have_counters = self.pending_sectors.is_some()
            || self.reallocated_sectors.is_some()
            || self.wear_percent.is_some()
            || self.uncorrectable_errors.is_some();
        if v == Verdict::Good && !have_counters && self.reported.is_empty() {
            v = Verdict::Unknown;
            why.push("No health data available for this drive.".into());
        }
        match v {
            Verdict::Failing => why.push(
                "Image this disk to another drive now and recover from the image. Every extra read can make it worse."
                    .into(),
            ),
            Verdict::Caution => why.push("Image the disk first, then recover from the image.".into()),
            _ => {}
        }
        self.verdict = Some(v);
        self.reasons = why;
    }
}

fn run(cmd: &str, args: &[&str]) -> Option<Vec<u8>> {
    let mut c = Command::new(cmd);
    c.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // The Linux app holds the right to ask drives for their health, but does
    // not give it to the programs it starts. This one needs it.
    #[cfg(target_os = "linux")]
    if cmd.ends_with("smartctl") {
        use std::os::unix::process::CommandExt;
        const DAC_OVERRIDE: libc::c_ulong = 1;
        const SYS_RAWIO: libc::c_ulong = 17;
        const SYS_ADMIN: libc::c_ulong = 21;
        unsafe {
            c.pre_exec(|| {
                for right in [DAC_OVERRIDE, SYS_RAWIO, SYS_ADMIN] {
                    // Fails without harm when the app does not hold it.
                    let raise = libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong;
                    libc::prctl(libc::PR_CAP_AMBIENT, raise, right, 0, 0);
                }
                Ok(())
            });
        }
    }
    c.output().ok().map(|o| o.stdout)
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_u64().map(|x| x as i64))
}

/// Query every physical disk. Never fails: drives without data come back with
/// an `Unknown` verdict.
pub fn query() -> Vec<DiskHealth> {
    let mut v = if cfg!(windows) { windows() } else { Vec::new() };
    if v.is_empty() {
        v = smartctl();
    }
    for d in &mut v {
        d.assess();
    }
    v
}

fn windows() -> Vec<DiskHealth> {
    const PS: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$r = foreach ($d in Get-PhysicalDisk) {
  $c = $null
  try { $c = $d | Get-StorageReliabilityCounter -ErrorAction Stop } catch {}
  [pscustomobject]@{
    Id = $d.DeviceId; Model = $d.FriendlyName; Serial = $d.SerialNumber
    Media = [string]$d.MediaType; Bus = [string]$d.BusType; Size = $d.Size
    Health = [string]$d.HealthStatus; Status = ($d.OperationalStatus -join ', ')
    Temp = $c.Temperature; Hours = $c.PowerOnHours; Wear = $c.Wear
    ReadUnc = $c.ReadErrorsUncorrected; WriteUnc = $c.WriteErrorsUncorrected
  }
}
@($r) | ConvertTo-Json -Compress
"#;
    let Some(out) = run(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", PS],
    ) else {
        return vec![];
    };
    let parsed: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
    let items = match parsed {
        Value::Array(a) => a,
        v @ Value::Object(_) => vec![v],
        _ => vec![],
    };
    items
        .iter()
        .map(|j| {
            let s = |k: &str| j[k].as_str().unwrap_or("").trim().to_string();
            let unc = match (int(&j["ReadUnc"]), int(&j["WriteUnc"])) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
            };
            let status = s("Status");
            let health = s("Health");
            DiskHealth {
                device: format!(r"\\.\PhysicalDrive{}", s("Id")),
                model: s("Model"),
                serial: s("Serial"),
                media: s("Media"),
                bus: s("Bus"),
                size: j["Size"].as_u64().unwrap_or(0),
                reported: if status.is_empty() || status == "OK" {
                    health
                } else {
                    format!("{health} ({status})")
                },
                temperature_c: int(&j["Temp"]).filter(|&t| t > 0),
                power_on_hours: int(&j["Hours"]),
                wear_percent: int(&j["Wear"]),
                uncorrectable_errors: unc,
                source: "Windows storage reliability counters".into(),
                ..Default::default()
            }
        })
        .collect()
}

/// Where smartctl is. Its folder is often missing from the search path of
/// desktop programs.
fn smartctl_path() -> String {
    [
        "/usr/sbin",
        "/usr/local/sbin",
        "/opt/homebrew/sbin",
        "/opt/homebrew/bin",
        "/usr/local/bin",
    ]
    .iter()
    .map(|d| format!("{d}/smartctl"))
    .find(|p| std::path::Path::new(p).is_file())
    .unwrap_or("smartctl".into())
}

fn smartctl() -> Vec<DiskHealth> {
    let cmd = smartctl_path();
    let Some(scan) = run(&cmd, &["--scan-open", "-j"]) else {
        return vec![];
    };
    let scan: Value = serde_json::from_slice(&scan).unwrap_or(Value::Null);
    let mut out = Vec::new();
    for dev in scan["devices"].as_array().into_iter().flatten() {
        let Some(name) = dev["name"].as_str() else {
            continue;
        };
        let Some(raw) = run(&cmd, &["-j", "-a", name]) else {
            continue;
        };
        let j: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        out.push(from_smartctl(name, &j));
    }
    out
}

/// Map `smartctl -j -a` output (ATA or NVMe) to [`DiskHealth`].
pub fn from_smartctl(name: &str, j: &Value) -> DiskHealth {
    let attr = |id: i64| -> Option<i64> {
        j["ata_smart_attributes"]["table"]
            .as_array()?
            .iter()
            .find(|a| int(&a["id"]) == Some(id))
            .and_then(|a| int(&a["raw"]["value"]))
    };
    let nvme = &j["nvme_smart_health_information_log"];
    let reported = match j["smart_status"]["passed"].as_bool() {
        Some(true) => "PASSED".to_string(),
        Some(false) => "FAILED".to_string(),
        None => String::new(),
    };
    DiskHealth {
        device: name.to_string(),
        model: j["model_name"].as_str().unwrap_or("").to_string(),
        serial: j["serial_number"].as_str().unwrap_or("").to_string(),
        media: match int(&j["rotation_rate"]) {
            Some(0) => "SSD".into(),
            Some(_) => "HDD".into(),
            None if !nvme.is_null() => "SSD".into(),
            None => String::new(),
        },
        bus: j["device"]["protocol"].as_str().unwrap_or("").to_string(),
        size: j["user_capacity"]["bytes"].as_u64().unwrap_or(0),
        reported,
        temperature_c: int(&j["temperature"]["current"]),
        power_on_hours: int(&j["power_on_time"]["hours"]),
        wear_percent: int(&nvme["percentage_used"])
            .or_else(|| attr(231).map(|life_left| 100 - life_left)),
        reallocated_sectors: attr(5),
        pending_sectors: attr(197),
        uncorrectable_errors: attr(198).or_else(|| int(&nvme["media_errors"])),
        source: "smartctl".into(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failing_ata_disk_is_flagged() {
        let j: Value = serde_json::from_str(
            r#"{"model_name":"OLD HDD","smart_status":{"passed":true},"rotation_rate":7200,
                "temperature":{"current":41},"power_on_time":{"hours":38000},
                "ata_smart_attributes":{"table":[
                  {"id":5,"raw":{"value":12}},{"id":197,"raw":{"value":3}},{"id":198,"raw":{"value":0}}]}}"#,
        )
        .unwrap();
        let mut d = from_smartctl("/dev/sda", &j);
        d.assess();
        assert_eq!(d.media, "HDD");
        assert_eq!(d.reallocated_sectors, Some(12));
        assert_eq!(d.verdict, Some(Verdict::Failing));
        assert!(d.reasons.iter().any(|r| r.contains("Image this disk")));
    }

    #[test]
    fn healthy_nvme_is_good() {
        let j: Value = serde_json::from_str(
            r#"{"model_name":"FAST NVME","smart_status":{"passed":true},
                "nvme_smart_health_information_log":{"percentage_used":3,"media_errors":0},
                "temperature":{"current":38}}"#,
        )
        .unwrap();
        let mut d = from_smartctl("/dev/nvme0", &j);
        d.assess();
        assert_eq!(d.media, "SSD");
        assert_eq!(d.verdict, Some(Verdict::Good));
    }
}
