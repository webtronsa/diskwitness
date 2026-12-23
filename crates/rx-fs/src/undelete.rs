//! Filesystem-level recovery of deleted files: names, folders, timestamps
//! and the exact clusters a file used, read from NTFS, FAT12/16/32, exFAT,
//! ReFS, ext2/3/4, XFS, Btrfs, HFS+ and APFS metadata. Read-only: everything here takes a [`BlockSource`].
//!
//! Each engine reports how much of a deleted file's space is still
//! unallocated ([`Entry::intact_percent`]). Unallocated is not proof the data
//! is untouched, but allocated space has almost certainly been reused.

use crate::bootsector::{identify, FsKind};
use crate::packed::Packed;
use rx_media::overlay::Trust;
use rx_media::{BlockSource, SliceSource};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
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
    /// In a deleted shadow copy: whether the contents can be relied on.
    pub trust: Trust,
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
    /// Rate it by what is left, but never as good: something is known to be wrong.
    pub(crate) fn at_most_partial(&mut self) {
        if self.chance != Chance::Unknown {
            self.chance = match Chance::from_percent(self.intact_percent) {
                Chance::Excellent | Chance::Good => Chance::Partial,
                c => c,
            };
        }
    }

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
            trust: Trust::Good,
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
/// Add a range to a set of ranges; returns how much of it was there already.
fn claim(set: &mut BTreeMap<u64, u64>, start: u64, end: u64) -> u64 {
    let (mut from, mut to, mut shared) = (start, end, 0);
    while let Some((&s, &e)) = set.range(..=end).next_back() {
        if e < start {
            break;
        }
        shared += e.min(end).saturating_sub(s.max(start));
        (from, to) = (from.min(s), to.max(e));
        set.remove(&s);
    }
    set.insert(from, to);
    shared
}

/// Two deleted files can claim the same space. The one written last has it;
/// the other was overwritten, or was in pieces that are not known any more.
/// Where that cannot be told, neither is called good.
fn doubt_shared(entries: &mut [Entry]) {
    // Elsewhere, files and versions of files may really share their data.
    let plain = |fs: &str| {
        ["FAT", "EXFAT", "NTFS", "EXT"]
            .iter()
            .any(|p| fs.starts_with(p))
    };
    let written = |e: &Entry| e.modified.max(e.created);
    let mut order: Vec<usize> = (0..entries.len())
        .filter(|&i| {
            let e = &entries[i];
            plain(e.fs) && e.deleted && !e.is_dir && e.extents.iter().any(|x| !x.sparse)
        })
        .collect();
    order.sort_by_key(|&i| std::cmp::Reverse(written(&entries[i])));
    let ranges = |e: &Entry| -> Vec<(u64, u64)> {
        let mut v: Vec<_> = e
            .extents
            .iter()
            .filter(|x| !x.sparse && x.len > 0)
            .map(|x| (x.offset, x.offset.saturating_add(x.len)))
            .collect();
        // Damaged lists may name the same place twice.
        v.sort_unstable();
        v.dedup();
        v
    };
    let mut taken = BTreeMap::new();
    let mut shared: HashMap<usize, u64> = HashMap::new();
    for group in order.chunk_by(|&a, &b| written(&entries[a]) == written(&entries[b])) {
        // The same file under two names is no conflict.
        let mut same: HashMap<Vec<(u64, u64)>, Vec<usize>> = HashMap::new();
        for &i in group {
            same.entry(ranges(&entries[i])).or_default().push(i);
        }
        let mut files: Vec<_> = same.into_iter().collect();
        files.sort_by_key(|f| f.1[0]);
        let mut count = |set: &mut BTreeMap<u64, u64>, f: &(Vec<(u64, u64)>, Vec<usize>)| {
            let n =
                f.0.iter()
                    .fold(0u64, |n, &(s, e)| n.saturating_add(claim(set, s, e)));
            for &i in &f.1 {
                let had = shared.entry(i).or_default();
                *had = had.saturating_add(n);
            }
        };
        // Against everything newer and the ones before it, then the ones after.
        files.iter().for_each(|f| count(&mut taken, f));
        let mut later = BTreeMap::new();
        files.iter().rev().for_each(|f| count(&mut later, f));
    }
    for (i, n) in shared.into_iter().filter(|s| s.1 > 0) {
        let e = &mut entries[i];
        let all = ranges(e)
            .iter()
            .fold(0u64, |n, (s, e)| n.saturating_add(e - s));
        let left = percent(all.saturating_sub(n), all);
        e.intact_percent = e.intact_percent.min(left);
        e.at_most_partial();
        let why = "another deleted file used the same space, so the contents may be wrong";
        e.note = Some(match e.note.take() {
            Some(n) => format!("{n}; {why}"),
            None => why.into(),
        });
    }
}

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
                doubt_shared(&mut entries);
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
                    judge(src, e);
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

/// Mark files whose contents may not be the old ones.
fn judge(src: &dyn BlockSource, e: &mut Entry) {
    let mut left = e.size;
    let mut parts: Vec<(u64, u64)> = Vec::new();
    for x in &e.extents {
        let n = x.len.min(left);
        left -= n;
        if !x.sparse && n > 0 {
            parts.push((x.offset, n));
        }
    }
    parts.extend(e.packed.iter().map(|p| (p.offset, p.len)));
    let of = |p: (u64, u64)| src.trust(e.volume_offset.saturating_add(p.0), p.1);
    let contents = parts.into_iter().map(of).max().unwrap_or_default();
    e.trust = e.trust.max(contents);
    if e.trust == Trust::Unsure {
        e.chance = Chance::Unknown;
    }
    let note = match contents {
        Trust::Good => return,
        Trust::Unsure => {
            "not certain: this space may have been used again after the shadow copy was deleted"
        }
        Trust::Lost => {
            e.chance = Chance::Poor;
            e.intact_percent = 0;
            "damaged: overwritten after the shadow copy was deleted"
        }
    };
    e.note = Some(match e.note.take() {
        Some(n) => format!("{note}; {n}"),
        None => note.into(),
    });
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
    fn space_claimed_twice() {
        let file = |name: &str, time: i64, start: u64, len: u64| {
            let mut e = Entry::new("FAT16", format!("/{name}"), name.into());
            (e.size, e.modified) = (len, Some(time));
            (e.intact_percent, e.chance) = (100, Chance::Excellent);
            e.extents = vec![Extent {
                offset: start,
                len,
                sparse: false,
            }];
            e
        };
        let mut v = vec![
            file("older", 10, 0, 4096),
            file("newer", 20, 2048, 4096),
            file("alone", 5, 8192, 4096),
            file("same time 1", 30, 20480, 4096),
            file("same time 2", 30, 22528, 4096),
            file("two names 1", 40, 40960, 4096),
            file("two names 2", 40, 40960, 4096),
            file("next to newer", 1, 6144, 2048),
        ];
        doubt_shared(&mut v);
        let got: Vec<_> = v.iter().map(|e| (e.intact_percent, e.chance)).collect();
        let (bad, fine) = ((50, Chance::Partial), (100, Chance::Excellent));
        assert_eq!(got, [bad, fine, fine, bad, bad, fine, fine, fine]);
        assert!(v[0].note.is_some() && v[1].note.is_none());

        // Where files may share their data, that is no reason for doubt.
        let mut v = vec![file("a", 1, 0, 4096), file("b", 2, 0, 4096)];
        v.iter_mut().for_each(|e| e.fs = "Btrfs");
        doubt_shared(&mut v);
        assert_eq!(v[0].chance, Chance::Excellent);
    }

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
