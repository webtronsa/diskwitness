//! Deterministic recovery plan from a triage scan. No AI here: these are
//! fixed rules, ordered from "cheapest and most complete" to "last resort".

use crate::scan::{ScanReport, Status};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Step {
    pub title: String,
    pub why: String,
    pub command: Option<String>,
}

fn step(title: &str, why: impl Into<String>, command: Option<&str>) -> Step {
    Step {
        title: title.into(),
        why: why.into(),
        command: command.map(String::from),
    }
}

pub fn recommend(r: &ScanReport, shadows: Option<usize>) -> Vec<Step> {
    let affected = r
        .status_counts
        .get(&Status::Encrypted)
        .copied()
        .unwrap_or(0)
        + r.status_counts
            .get(&Status::PartiallyEncrypted)
            .copied()
            .unwrap_or(0);
    let partial = r
        .status_counts
        .get(&Status::PartiallyEncrypted)
        .copied()
        .unwrap_or(0);
    let mut s = vec![step(
        "Isolate the machine; do not wipe or reinstall",
        "Disconnect network and shared drives to stop further encryption. If the family keeps keys in memory \
         (e.g. WannaCry), do not reboot before capturing RAM. Report the incident to your national CERT/police.",
        None,
    )];
    s.push(step(
        "Image the disk before any recovery attempt",
        "Every later step then runs on the image. Deleted originals in free space are overwritten by any new writes, \
         including installing tools on the same disk.",
        Some("diskwitness image \\\\.\\PhysicalDrive0 E:\\case\\disk0.img"),
    ));
    match shadows {
        Some(n) if n > 0 => s.push(step(
            "Restore from Volume Shadow Copies",
            format!("{n} snapshot(s) survived. A snapshot from before the attack restores files completely."),
            Some("diskwitness ransom shadows --copy <ID> \"Users\\Name\\Documents\" E:\\restored"),
        )),
        Some(_) => s.push(step(
            "Shadow copies were deleted",
            "None are left on this computer. If you have an older image of the drive, or its disk, look for snapshots in that.",
            Some("diskwitness snapshots E:\\case\\disk0.img"),
        )),
        None => s.push(step(
            "Check Volume Shadow Copies",
            "Run from an elevated prompt on the affected Windows machine (or on the attached disk).",
            Some("diskwitness ransom shadows"),
        )),
    }
    if let Some(c) = r.candidates.first() {
        s.push(step(
            &format!("Check for a free decryptor: likely family {}", c.family.name),
            format!("{} Evidence: {}. Confirm at https://www.nomoreransom.org and https://id-ransomware.malwarehunterteam.com.",
                c.family.decryptor, c.evidence.join("; ")),
            None,
        ));
    } else if affected > 0 {
        s.push(step(
            "Identify the family",
            "No known extension or note matched. Upload one ransom note and one encrypted sample to ID Ransomware \
             (https://id-ransomware.malwarehunterteam.com) — never the whole disk.",
            None,
        ));
    }
    if affected > 0 {
        s.push(step(
            "Carve deleted originals from the disk image",
            "Many families write the encrypted copy to a new file and delete the original. Its data stays in free \
             space until overwritten.",
            Some("diskwitness carve E:\\case\\disk0.img E:\\case\\carved"),
        ));
    }
    if partial > 0 {
        s.push(step(
            "Salvage partially encrypted files",
            format!("{partial} file(s) are only partly encrypted. Large files (VM disks, databases, archives, videos) \
                     often keep most of their content."),
            Some("diskwitness ransom salvage <file-or-folder> E:\\case\\salvaged"),
        ));
    }
    if affected > 0 {
        s.push(step(
            "Try known-plaintext recovery",
            "Find one file that exists both encrypted and as an original (an e-mail attachment, a backup, a stock \
             Windows file). If the malware used weak crypto, this recovers the key for all files.",
            Some("diskwitness ransom keystream --original a.pdf --encrypted a.pdf.locked --apply <folder> E:\\case\\decrypted"),
        ));
    }
    s
}
