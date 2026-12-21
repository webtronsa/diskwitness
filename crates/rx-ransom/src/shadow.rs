//! Windows Volume Shadow Copies. Ransomware usually tries to delete them
//! (`vssadmin delete shadows`), but it often fails — when it runs without
//! admin rights, when it crashes, or on volumes it skipped. Check them first:
//! a surviving snapshot is a full, clean restore.
//!
//! Listing uses `vssadmin list shadows` (needs an elevated prompt). Files are
//! copied out through the snapshot's device path, which is read-only by
//! nature. Phase 2 adds parsing VSS stores straight from a disk image, so
//! snapshots can be recovered even from a non-booting machine.

use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Shadow {
    pub id: String,
    pub original_volume: String,
    /// e.g. `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy3`
    pub device: String,
    pub created: String,
}

/// Parse English `vssadmin list shadows` output.
pub fn parse_vssadmin(out: &str) -> Vec<Shadow> {
    let mut v: Vec<Shadow> = Vec::new();
    let mut created = String::new();
    for line in out.lines().map(str::trim) {
        if let Some(i) = line.find("creation time:") {
            created = line[i + "creation time:".len()..].trim().to_string();
        } else if let Some(id) = line.strip_prefix("Shadow Copy ID:") {
            v.push(Shadow {
                id: id.trim().to_string(),
                created: created.clone(),
                ..Default::default()
            });
        } else if let Some(s) = v.last_mut() {
            if let Some(x) = line.strip_prefix("Original Volume:") {
                s.original_volume = x.trim().to_string();
            } else if let Some(x) = line.strip_prefix("Shadow Copy Volume:") {
                s.device = x.trim().to_string();
            }
        }
    }
    v
}

#[cfg(windows)]
pub fn list() -> anyhow::Result<Vec<Shadow>> {
    let out = std::process::Command::new("vssadmin")
        .args(["list", "shadows"])
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() && !text.contains("No items found") {
        anyhow::bail!(
            "vssadmin failed (run DiskWitness from an elevated prompt): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(parse_vssadmin(&text))
}

#[cfg(not(windows))]
pub fn list() -> anyhow::Result<Vec<Shadow>> {
    anyhow::bail!("live shadow-copy access is Windows-only; VSS parsing from disk images is planned for Phase 2")
}

/// Copy `rel` (a file or folder relative to the volume root, e.g.
/// `Users\Ann\Documents`) out of snapshot `device` into `dest`.
/// Returns the files copied.
pub fn copy_out(device: &str, rel: &str, dest: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let rel = rel.trim_start_matches(['\\', '/']);
    // Strip a drive prefix such as "C:\" if the user pasted a full path.
    let rel = if rel.len() >= 2 && rel.as_bytes()[1] == b':' {
        rel[2..].trim_start_matches(['\\', '/'])
    } else {
        rel
    };
    let root = PathBuf::from(format!("{}\\", device.trim_end_matches('\\')));
    let src = root.join(rel);
    let mut copied = Vec::new();
    if src.is_file() {
        std::fs::create_dir_all(dest)?;
        let to = dest.join(src.file_name().unwrap_or_default());
        std::fs::copy(&src, &to)?;
        copied.push(to);
        return Ok(copied);
    }
    anyhow::ensure!(src.is_dir(), "{} not found in snapshot", src.display());
    for e in walkdir::WalkDir::new(&src)
        .into_iter()
        .filter_map(Result::ok)
    {
        let relp = e.path().strip_prefix(&src)?;
        let to = dest.join(relp);
        if e.file_type().is_dir() {
            std::fs::create_dir_all(&to)?;
        } else if e.file_type().is_file() {
            if let Some(p) = to.parent() {
                std::fs::create_dir_all(p)?;
            }
            if std::fs::copy(e.path(), &to).is_ok() {
                copied.push(to);
            }
        }
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_vssadmin_output() {
        let s = r"vssadmin 1.1 - Volume Shadow Copy Service administrative command-line tool
(C) Copyright 2001-2013 Microsoft Corp.

Contents of shadow copy set ID: {aaaa}
   Contained 1 shadow copies at creation time: 12/18/2026 9:00:01 AM
      Shadow Copy ID: {1111-2222}
         Original Volume: (C:)\\?\Volume{abcd}\
         Shadow Copy Volume: \\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy4
         Originating Machine: PC
";
        let v = parse_vssadmin(s);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, "{1111-2222}");
        assert_eq!(
            v[0].device,
            r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy4"
        );
        assert_eq!(v[0].created, "12/18/2026 9:00:01 AM");
        assert!(v[0].original_volume.starts_with("(C:)"));
    }
}
