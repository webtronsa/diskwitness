//! Filesystem-level recovery of deleted files: names, folders, timestamps
//! and the exact clusters a file used, read from NTFS, FAT12/16/32, exFAT,
//! ReFS, ext2/3/4, XFS, Btrfs, HFS+ and APFS metadata. Read-only: everything here takes a [`BlockSource`].
//!
//! Each engine reports how much of a deleted file's space is still
//! unallocated ([`Entry::intact_percent`]). Unallocated is not proof the data
//! is untouched, but allocated space has almost certainly been reused.

use crate::bootsector::{identify, FsKind};
use crate::packed::Packed;
use rx_media::{BlockSource, SliceSource};
use serde::Serialize;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A run of bytes inside the volume. `sparse` runs read as zeros.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extent {
    pub offset: u64,
    pub len: u64,
    pub sparse: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Chance {
    /// All of the file's clusters are still free.
    Excellent,
    /// At least 90 % free.
    Good,
    /// Some clusters reused: expect damage.
    Partial,
    /// Little or nothing left.
    Poor,
    /// The filesystem gives no way to tell (e.g. start cluster cleared).
    Unknown,
}

impl Chance {
    pub fn from_percent(p: u8) -> Self {
        match p {
            100 => Chance::Excellent,
            90..=99 => Chance::Good,
            30..=89 => Chance::Partial,
            _ => Chance::Poor,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// Index in the scan result; used to ask for a recovery.
    pub id: usize,
    pub fs: &'static str,
    /// Byte offset of the volume inside the scanned source.
    pub volume_offset: u64,
    /// Full path inside the volume, `/`-separated, starting with `/`.
    pub path: String,
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
    pub deleted: bool,
    /// Unix seconds.
    pub modified: Option<i64>,
    pub created: Option<i64>,
    pub intact_percent: u8,
    pub chance: Chance,
    /// Anything the user should know (compressed, start cluster lost…).
    pub note: Option<String>,
    #[serde(skip)]
    pub extents: Vec<Extent>,
    #[serde(skip)]
    pub resident: Option<Vec<u8>>,
    /// Compressed data for some of the extents, which are marked sparse.
    #[serde(skip)]
    pub packed: Vec<Packed>,
    /// Set when macOS stored the file compressed. The extents are then those
    /// of the compressed data.
    #[serde(skip)]
    pub macos: Option<Box<crate::decmpfs::Stored>>,
}

impl Entry {
    pub(crate) fn new(fs: &'static str, path: String, name: String) -> Self {
        Entry {
            id: 0,
            fs,
            volume_offset: 0,
            path,
            name,
            size: 0,
            is_dir: false,
            deleted: true,
            modified: None,
            created: None,
            intact_percent: 0,
            chance: Chance::Unknown,
            note: None,
            extents: vec![],
            resident: None,
            packed: vec![],
            macos: None,
        }
    }

    /// A compressed file whose data is kept in its record.
    pub(crate) fn stored_in_record(&mut self, s: crate::decmpfs::Stored) {
        self.size = s.size;
        if !s.supported() {
            self.note = Some("stored with an unknown kind of macOS compression".into());
        } else if s.sound() {
            self.intact_percent = 100;
            self.chance = Chance::Excellent;
        } else {
            self.chance = Chance::Poor;
            self.note = Some("its compressed data is damaged".into());
        }
        self.macos = Some(Box::new(s));
    }
}

#[derive(Clone, Default)]
pub struct Options {
    /// Also list files that are not deleted (useful on a damaged volume).
    pub include_live: bool,
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Options {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    }
}

/// Progress callback: (phase, done, total).
pub type Progress<'a> = &'a mut dyn FnMut(&str, u64, u64);

#[derive(Debug, Clone, Serialize)]
pub struct VolumeScan {
    pub offset: u64,
    pub length: u64,
    pub fs: String,
    pub label: String,
    pub error: Option<String>,
    pub files: usize,
}

#[derive(Debug, Default, Serialize)]
pub struct ScanResult {
    pub volumes: Vec<VolumeScan>,
    pub entries: Vec<Entry>,
    pub cancelled: bool,
}

/// Filesystems the undelete engines understand. Wider than [`FsKind`], which
/// covers only the ones identified by a boot sector.
enum Volume {
    Boot(FsKind),
    Ext,
    HfsPlus,
    Apfs,
    Xfs,
    Btrfs,
    Refs,
    Optical,
}

impl Volume {
    fn detect(vol: &dyn BlockSource) -> Option<Self> {
        if let Some(i) = vol.read_vec(0, 512).ok().as_deref().and_then(identify) {
            return Some(Volume::Boot(i.kind));
        }
        if crate::refs::detect(vol) {
            Some(Volume::Refs)
        } else if crate::apfs::detect(vol) {
            Some(Volume::Apfs)
        } else if crate::hfsplus::detect(vol) {
            Some(Volume::HfsPlus)
        } else if crate::xfs::detect(vol) {
            Some(Volume::Xfs)
        } else if crate::ext4::detect(vol) {
            Some(Volume::Ext)
        } else {
            // Last: spare Btrfs headers outlive a new format.
            crate::btrfs::detect(vol)
                .then_some(Volume::Btrfs)
                .or_else(|| crate::optical::detect(vol).then_some(Volume::Optical))
        }
    }

    fn name(&self) -> String {
        match self {
            Volume::Boot(k) => format!("{k:?}").to_uppercase(),
            Volume::Ext => "EXT4".into(),
            Volume::HfsPlus => "HFS+".into(),
            Volume::Apfs => "APFS".into(),
            Volume::Xfs => "XFS".into(),
            Volume::Btrfs => "Btrfs".into(),
            Volume::Refs => "ReFS".into(),
            Volume::Optical => "ISO/UDF".into(),
        }
    }
}

fn scan_volume(
    vol: &dyn BlockSource,
    kind: &Volume,
    opts: &Options,
    progress: Progress,
) -> anyhow::Result<(String, Vec<Entry>)> {
    match kind {
        Volume::Boot(FsKind::Ntfs) => crate::ntfs::scan(vol, opts, progress),
        Volume::Boot(FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32) => {
            crate::fat::scan(vol, opts, progress)
        }
        Volume::Boot(FsKind::ExFat) => crate::exfat::scan(vol, opts, progress),
        Volume::Ext => crate::ext4::scan(vol, opts, progress),
        Volume::HfsPlus => crate::hfsplus::scan(vol, opts, progress),
        Volume::Apfs => crate::apfs::scan(vol, opts, progress),
        Volume::Xfs => crate::xfs::scan(vol, opts, progress),
        Volume::Btrfs => crate::btrfs::scan(vol, opts, progress),
        Volume::Refs => crate::refs::scan(vol, opts, progress),
        Volume::Optical => crate::optical::scan(vol, opts, progress),
    }
}

/// Scan a volume, an image of one, or a whole disk (every partition with a
/// supported filesystem).
pub fn scan_source(src: &dyn BlockSource, opts: &Options, progress: Progress) -> ScanResult {
    let mut out = ScanResult::default();
    let mut targets: Vec<(u64, u64)> = Vec::new();
    let head = src.read_vec(0, 512).ok();
    if head.as_deref().and_then(identify).is_some() {
        targets.push((0, src.size()));
    } else if let Ok(t) = rx_partition::volumes(src) {
        for p in t.partitions {
            targets.push((p.offset(), p.len()));
        }
    }
    // Discs that a computer can start from have a partition table as well,
    // which describes parts of the disc.
    if !targets.is_empty() {
        let disc = src
            .read_vec(32768, 6)
            .is_ok_and(|b| b.len() == 6 && &b[1..] == b"CD001");
        if disc && Volume::detect(src).is_some_and(|v| matches!(v, Volume::Optical)) {
            targets = vec![(0, src.size())];
        }
    }
    if targets.is_empty() && Volume::detect(src).is_some() {
        targets.push((0, src.size()));
    }
    for (offset, length) in targets {
        if opts.cancelled() {
            out.cancelled = true;
            break;
        }
        let vol = SliceSource {
            inner: src,
            start: offset,
            len: length.min(src.size().saturating_sub(offset)),
        };
        let Some(kind) = Volume::detect(&vol) else {
            continue;
        };
        let fs = kind.name();
        match scan_volume(&vol, &kind, opts, progress) {
            Ok((label, mut entries)) => {
                out.volumes.push(VolumeScan {
                    offset,
                    length,
                    // The engine knows the exact version (EXT3, HFSX…).
                    fs: entries.first().map_or(fs, |e| e.fs.to_string()),
                    label,
                    error: None,
                    files: entries.len(),
                });
                for e in &mut entries {
                    e.volume_offset = offset;
                    e.id = out.entries.len();
                    out.entries.push(e.clone());
                }
            }
            Err(e) => out.volumes.push(VolumeScan {
                offset,
                length,
                fs,
                label: String::new(),
                error: Some(format!("{e:#}")),
                files: 0,
            }),
        }
    }
    out.cancelled |= opts.cancelled();
    out
}

/// Copy a found file's bytes to `out`. Returns the number of bytes written.
pub fn recover(src: &dyn BlockSource, e: &Entry, out: &mut dyn Write) -> anyhow::Result<u64> {
    if let Some(r) = &e.resident {
        let n = (e.size as usize).min(r.len());
        out.write_all(&r[..n])?;
        return Ok(n as u64);
    }
    if let Some(m) = &e.macos {
        return m.write(src, e.volume_offset, out);
    }
    let mut left = e.size;
    let mut buf = vec![0u8; 1 << 20];
    for (i, x) in e.extents.iter().enumerate() {
        let mut pos = 0u64;
        let unpacked = match e.packed.binary_search_by_key(&i, |p| p.extent) {
            Ok(k) => Some((e.packed[k].read(src, e.volume_offset)?, e.packed[k].skip)),
            Err(_) => None,
        };
        while pos < x.len && left > 0 {
            let n = (x.len - pos).min(left).min(buf.len() as u64) as usize;
            if let Some((d, skip)) = &unpacked {
                let from = (skip + pos) as usize;
                let have = d.get(from..(from + n).min(d.len())).unwrap_or_default();
                buf[..have.len()].copy_from_slice(have);
                buf[have.len()..n].fill(0);
            } else if x.sparse {
                buf[..n].fill(0);
            } else {
                let at = [x.offset, pos, n as u64]
                    .iter()
                    .try_fold(e.volume_offset, |a, b| a.checked_add(*b))
                    .ok_or_else(|| anyhow::anyhow!("its block list is damaged"))?;
                src.read_at(at - n as u64, &mut buf[..n])?;
            }
            out.write_all(&buf[..n])?;
            pos += n as u64;
            left -= n as u64;
        }
        if left == 0 {
            break;
        }
    }
    Ok(e.size - left)
}

/// Merge a list of cluster numbers into byte extents.
pub(crate) fn clusters_to_extents(
    clusters: &[u64],
    cluster_size: u64,
    to_offset: impl Fn(u64) -> u64,
) -> Vec<Extent> {
    let mut v: Vec<Extent> = Vec::new();
    for &c in clusters {
        let off = to_offset(c);
        if let Some(last) = v.last_mut() {
            if last.offset + last.len == off {
                last.len += cluster_size;
                continue;
            }
        }
        v.push(Extent {
            offset: off,
            len: cluster_size,
            sparse: false,
        });
    }
    v
}

pub(crate) fn percent(free: u64, total: u64) -> u8 {
    if free >= total {
        100
    } else {
        ((free * 100) / total).min(99) as u8
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// FAT/exFAT packed date + time (local time, treated as UTC).
pub(crate) fn dos_datetime(date: u16, time: u16) -> Option<i64> {
    let (y, m, d) = (
        1980 + (date >> 9) as i64,
        ((date >> 5) & 15) as i64,
        (date & 31) as i64,
    );
    if !(1..=12).contains(&m) || d == 0 {
        return None;
    }
    let (h, mi, s) = (
        (time >> 11) as i64,
        ((time >> 5) & 63) as i64,
        ((time & 31) * 2) as i64,
    );
    Some(days_from_civil(y, m, d) * 86_400 + h * 3600 + mi * 60 + s)
}

pub(crate) fn utf16(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|&u| u == 0 || u == 0xFFFF)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

pub(crate) fn utf16_bytes(b: &[u8]) -> Vec<u16> {
    b.as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn impossible_place_is_refused() {
        let src = rx_media::MemSource {
            name: "m".into(),
            data: vec![0; 512],
        };
        let mut e = Entry::new("NTFS", "/a".into(), "a".into());
        (e.size, e.volume_offset) = (100, 512);
        e.extents = vec![Extent {
            offset: u64::MAX - 100,
            len: 100,
            sparse: false,
        }];
        assert!(recover(&src, &e, &mut Vec::new()).is_err());
    }

    #[test]
    fn civil_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        // 2024-02-29 12:34:56
        let date = ((2024 - 1980) << 9) | (2 << 5) | 29;
        let time = (12 << 11) | (34 << 5) | (56 / 2);
        assert_eq!(dos_datetime(date, time), Some(1_709_210_096));
    }

    #[test]
    fn extents_merge() {
        let e = clusters_to_extents(&[5, 6, 7, 10], 4096, |c| c * 4096);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].len, 3 * 4096);
        assert_eq!(e[1].offset, 10 * 4096);
    }
}
