//! Repair engine — the only code in DiskWitness that writes to a disk.
//!
//! Every repair follows the same path:
//!
//! 1. **Diagnose** ([`diagnose`]) reads the disk (read-only) and proposes
//!    [`Plan`]s, each a short list of sector writes with the bytes that are
//!    there now and the bytes that will replace them.
//! 2. **Preview**: the plan is shown to the user; nothing has been written.
//! 3. **Apply** ([`apply`]) re-reads every target sector and refuses if the disk
//!    changed since the preview, then writes a journal holding the original
//!    sectors *to another drive*, flushes it, writes the new sectors, and reads
//!    them back to verify.
//! 4. **Undo** ([`undo`]) restores the original sectors from the journal, but
//!    only where the disk still holds exactly what the repair wrote.
//!
//! Changes to partitions ([`partition`]) take the same steps, but can copy whole
//! partitions, so they have a journal of their own ([`change`]) that also lets
//! an interrupted change be finished.

pub mod boot;
pub mod capacity;
pub mod change;
pub mod gpt;
pub mod lost;
pub mod partition;
mod target;
pub mod volume;
pub use target::on_same_drive;

use anyhow::{bail, Context, Result};
use rx_media::BlockSource;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub use target::Target;

/// One sector-range write.
#[derive(Debug, Clone, Serialize)]
pub struct Write {
    pub offset: u64,
    /// What this range is, e.g. "primary GPT header (LBA 1)".
    pub what: String,
    #[serde(skip)]
    pub old: Vec<u8>,
    #[serde(skip)]
    pub new: Vec<u8>,
    /// Shown in previews.
    pub len: usize,
    pub bytes_changed: usize,
}

impl Write {
    pub fn new(offset: u64, what: impl Into<String>, old: Vec<u8>, new: Vec<u8>) -> Self {
        assert_eq!(old.len(), new.len(), "write must not change length");
        let bytes_changed = old.iter().zip(&new).filter(|(a, b)| a != b).count();
        Self {
            offset,
            what: what.into(),
            len: new.len(),
            bytes_changed,
            old,
            new,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Data is unreachable until this is fixed.
    Critical,
    /// The disk works, but a safety copy is missing or stale.
    Advisory,
}

/// A proposed repair. Nothing is written until [`apply`] is called.
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    /// Stable id, e.g. `gpt-primary` or `boot-ntfs@1048576`.
    pub id: String,
    pub title: String,
    /// What is wrong and how the repair fixes it, in plain language.
    pub problem: String,
    pub fix: String,
    pub severity: Severity,
    pub writes: Vec<Write>,
}

/// Find problems that can be repaired safely. Read-only.
pub fn diagnose(src: &dyn BlockSource) -> Vec<Plan> {
    let mut plans = Vec::new();
    plans.extend(gpt::diagnose(src));
    plans.extend(boot::diagnose(src));
    // Repairs whose bytes already match (nothing to do) are dropped.
    for p in &mut plans {
        p.writes.retain(|w| w.bytes_changed > 0);
    }
    plans.retain(|p| !p.writes.is_empty());
    plans
}

// ------------------------------------------------------------------ journal

pub const JOURNAL_FORMAT: &str = "diskwitness-repair-journal/1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalWrite {
    pub offset: u64,
    pub what: String,
    pub old_hex: String,
    pub old_sha256: String,
    pub new_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Journal {
    pub format: String,
    pub tool_version: String,
    pub created_unix: u64,
    pub target: String,
    pub target_size: u64,
    pub plan_id: String,
    pub title: String,
    /// `pending` while writing, `applied` when every write verified,
    /// `undone` after a successful undo.
    pub state: String,
    pub writes: Vec<JournalWrite>,
}

fn sha(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn save_journal(j: &Journal, path: &Path) -> Result<()> {
    use std::io::Write as _;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = std::fs::File::create(&tmp)
            .with_context(|| format!("creating journal {}", tmp.display()))?;
        f.write_all(&serde_json::to_vec_pretty(j)?)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn load_journal(path: &Path) -> Result<Journal> {
    let j: Journal = serde_json::from_slice(
        &std::fs::read(path).with_context(|| format!("reading {}", path.display()))?,
    )
    .context("not a DiskWitness repair journal")?;
    if j.format != JOURNAL_FORMAT {
        bail!("unsupported journal format {}", j.format);
    }
    Ok(j)
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn new_journal_path(dir: &Path, id: &str) -> PathBuf {
    let safe: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("diskwitness-repair-{}-{safe}.json", now_unix()))
}

/// Refuse to keep the journal on the disk being repaired.
fn check_journal_location(target: &str, journal_dir: &Path) -> Result<()> {
    if target::on_same_drive(target, journal_dir) {
        bail!("the journal must be saved on a different drive from the one being repaired");
    }
    let t = target.to_ascii_uppercase();
    let j = std::path::absolute(journal_dir)?
        .to_string_lossy()
        .to_ascii_uppercase();
    // \\.\E: or E:\ style volume targets.
    if let Some(letter) = t
        .strip_prefix(r"\\.\")
        .and_then(|r| r.strip_suffix(':'))
        .filter(|l| l.len() == 1)
    {
        if j.starts_with(&format!("{letter}:")) {
            bail!("the journal must be saved on a different drive from the one being repaired");
        }
    }
    Ok(())
}

/// Apply one plan. Returns the journal path. The plan must come from a
/// [`diagnose`] of the same target.
pub fn apply(target_path: &str, plan: &Plan, journal_dir: &Path) -> Result<PathBuf> {
    check_journal_location(target_path, journal_dir)?;
    std::fs::create_dir_all(journal_dir)?;
    let ranges: Vec<(u64, u64)> = plan
        .writes
        .iter()
        .map(|w| (w.offset, w.len as u64))
        .collect();
    let t = Target::open(target_path, &ranges)?;

    // 1. The disk must still hold exactly what the preview showed.
    for w in &plan.writes {
        let now = t.read(w.offset, w.len)?;
        if now != w.old {
            bail!(
                "{} changed since the preview; nothing was written. Check the disk again.",
                w.what
            );
        }
    }

    // 2. Journal first, flushed to another drive.
    let path = new_journal_path(journal_dir, &plan.id);
    let mut j = Journal {
        format: JOURNAL_FORMAT.into(),
        tool_version: env!("CARGO_PKG_VERSION").into(),
        created_unix: now_unix(),
        target: target_path.into(),
        target_size: t.size(),
        plan_id: plan.id.clone(),
        title: plan.title.clone(),
        state: "pending".into(),
        writes: plan
            .writes
            .iter()
            .map(|w| JournalWrite {
                offset: w.offset,
                what: w.what.clone(),
                old_hex: hex::encode(&w.old),
                old_sha256: sha(&w.old),
                new_sha256: sha(&w.new),
            })
            .collect(),
    };
    save_journal(&j, &path)?;

    // 3. Write and verify; on any failure put the originals back.
    let mut done: Vec<&Write> = Vec::new();
    let result = (|| -> Result<()> {
        for w in &plan.writes {
            t.write(w.offset, &w.new)?;
            done.push(w);
        }
        t.flush()?;
        for w in &plan.writes {
            if t.read(w.offset, w.len)? != w.new {
                bail!("{}: read-back after writing did not match", w.what);
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        let mut restored = true;
        for w in done.iter().rev() {
            restored &= t.write(w.offset, &w.old).is_ok();
        }
        let _ = t.flush();
        j.state = if restored { "rolled_back" } else { "failed" }.into();
        let _ = save_journal(&j, &path);
        return Err(e.context(if restored {
            "repair failed and the original sectors were put back"
        } else {
            "repair failed; use the journal to undo"
        }));
    }
    j.state = "applied".into();
    save_journal(&j, &path)?;
    Ok(path)
}

#[derive(Debug, Serialize)]
pub struct UndoReport {
    pub restored: usize,
    pub already_original: usize,
}

/// Restore the sectors a repair changed.
pub fn undo(journal_path: &Path, target_override: Option<&str>) -> Result<UndoReport> {
    let mut j = load_journal(journal_path)?;
    let target_path = target_override.unwrap_or(&j.target).to_string();
    let ranges: Vec<(u64, u64)> = j
        .writes
        .iter()
        .map(|w| (w.offset, (w.old_hex.len() / 2) as u64))
        .collect();
    let t = Target::open(&target_path, &ranges)?;
    if t.size() != j.target_size {
        bail!(
            "{} is {} bytes but the repair was made on a {}-byte disk; is this the right disk?",
            target_path,
            t.size(),
            j.target_size
        );
    }
    // A size test may have been cut off on a drive that garbles what it is
    // given, so its blocks are put back whatever they hold now.
    let any = j.plan_id == capacity::PLAN;
    // Check everything before writing anything.
    let mut todo = Vec::new();
    let mut already = 0;
    for w in &j.writes {
        let old = hex::decode(&w.old_hex).context("journal is damaged")?;
        if sha(&old) != w.old_sha256 {
            bail!("journal is damaged ({}): checksum mismatch", w.what);
        }
        let now = sha(&t.read(w.offset, old.len())?);
        if now == w.old_sha256 {
            already += 1;
        } else if now == w.new_sha256 || any {
            todo.push((w, old));
        } else {
            bail!(
                "{} has changed since the repair; undo stopped before writing anything",
                w.what
            );
        }
    }
    for (w, old) in &todo {
        t.write(w.offset, old)?;
    }
    t.flush()?;
    for (w, old) in &todo {
        if !any && &t.read(w.offset, old.len())? != old {
            bail!("{}: read-back after undo did not match", w.what);
        }
    }
    j.state = "undone".into();
    save_journal(&j, journal_path)?;
    Ok(UndoReport {
        restored: todo.len(),
        already_original: already,
    })
}

pub(crate) fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
pub(crate) fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
pub(crate) fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::FileSource;

    #[test]
    fn apply_then_undo_on_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("disk.img");
        let journals = dir.path().join("journals");
        let good = gpt::tests::disk();
        let mut damaged = good.clone();
        damaged[512..1024].fill(0);
        std::fs::write(&img, &damaged).unwrap();
        let p = img.to_str().unwrap();

        let plans = diagnose(&FileSource::open(p).unwrap());
        let plan = plans.iter().find(|x| x.id == "gpt-primary").unwrap();
        let j = apply(p, plan, &journals).unwrap();
        assert_eq!(std::fs::read(&img).unwrap(), good, "repair is byte-exact");
        assert_eq!(load_journal(&j).unwrap().state, "applied");
        assert!(diagnose(&FileSource::open(p).unwrap()).is_empty());

        let r = undo(&j, None).unwrap();
        assert_eq!(r.restored, 1);
        assert_eq!(std::fs::read(&img).unwrap(), damaged, "undo is byte-exact");
        assert_eq!(load_journal(&j).unwrap().state, "undone");
        // A second undo finds everything already original.
        assert_eq!(undo(&j, None).unwrap().restored, 0);
    }

    #[test]
    fn apply_refuses_if_disk_changed_after_preview() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("disk.img");
        let mut d = gpt::tests::disk();
        d[512..1024].fill(0);
        std::fs::write(&img, &d).unwrap();
        let p = img.to_str().unwrap();
        let plans = diagnose(&FileSource::open(p).unwrap());
        d[600] = 9; // something else wrote to the disk
        std::fs::write(&img, &d).unwrap();
        let e = apply(p, &plans[0], &dir.path().join("j")).unwrap_err();
        assert!(e.to_string().contains("changed since the preview"));
        assert_eq!(std::fs::read(&img).unwrap(), d, "nothing written");
    }
}
