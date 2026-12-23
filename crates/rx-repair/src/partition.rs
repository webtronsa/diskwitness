//! Works out changes to a disk's partitions: converting between MBR and GPT,
//! moving a partition's end over free space, and moving a whole partition.
//! Nothing is written here; [`crate::change`] carries a plan out.
//!
//! The volume inside a partition never changes size. Moving copies it as it
//! is, except that boot sectors which record their place are brought up to
//! date.

use crate::change::{self, Change, Fit, Move, Outcome, Patch, Progress, Stage, View};
use crate::volume::{self, Volume};
use crate::{boot, gpt, le16, le32, le64, lost, Target};
use anyhow::{bail, ensure, Context, Result};
use rx_media::{BlockSource, SECTOR};
use std::path::Path;

const MIB: u64 = 1 << 20;

const BASIC: &str = "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7";
const MSR: &str = "E3C9E316-0B5C-4DB8-817D-F92DF00215AE";
const EFI: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
const RECOVERY: &str = "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC";
const LINUX: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";
const SWAP: &str = "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F";
/// Linux root, /home and /boot, which an MBR all calls "Linux".
const LINUX_TOO: [&str; 3] = [
    "4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709",
    "933AC7E1-2EB4-4F13-B844-0E14E2AEF915",
    "BC13C2FF-59E6-4262-A352-B275FD6F7172",
];
/// Windows dynamic disks and Linux arrays: spread over more than a partition.
const SHARED: [&str; 5] = [
    "5808C8AA-7E8F-42E0-85D2-E1E90434CFB3",
    "AF9B60A0-1431-4F62-BC68-3311714A69AD",
    "A19D880F-05FC-4D3B-A006-743F0F84911E",
    "0x42",
    "0xFD",
];
/// Marks a partition that is being moved, so that no system opens it if the
/// move is cut off: an own GPT type, and an MBR type set aside for private use.
const MOVING: &str = "6C2A1E0D-93B5-4D57-8F0E-44495357544E";
const MOVING_MBR: u8 = 0x7F;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Size {
    /// Up to the next partition or the end of the disk.
    Max,
    /// Just enough for the volume inside.
    Min,
    Bytes(u64),
}

/// `index` is the partition number that [`rx_partition::read_table`] gives.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    ToGpt,
    ToMbr,
    Resize { index: usize, size: Size },
    Move { index: usize, to: u64 },
}

/// Work out a change. The disk is locked while it is looked at, because a
/// volume that is in use cannot be judged; nothing is written.
pub fn preview(target: &str, op: &Op) -> Result<Change> {
    let t = Target::open_exclusive(target)?;
    plan(&View(&t), op)
}

/// Carry out a change that [`preview`] returned.
pub fn apply(
    target: &str,
    op: &Op,
    shown: &Change,
    journal_dir: &Path,
    say: Progress,
) -> Result<Outcome> {
    change::apply(target, shown, journal_dir, &|src| plan(src, op), say)
}

pub fn plan(src: &dyn BlockSource, op: &Op) -> Result<Change> {
    let l = Layout::read(src)?;
    match *op {
        Op::ToGpt => to_gpt(src, &l),
        Op::ToMbr => to_mbr(src, &l),
        Op::Resize { index, size } => resize(src, &l, index, size),
        Op::Move { index, to } => shift(src, &l, index, to),
    }
}

// ------------------------------------------------------------ layout

struct Part {
    index: usize,
    start: u64,
    /// First sector after it.
    end: u64,
    type_id: String,
    name: String,
    active: bool,
    /// Place in the table; None inside an extended partition.
    slot: Option<usize>,
}

impl Part {
    fn offset(&self) -> u64 {
        self.start * SECTOR
    }
    fn len(&self) -> u64 {
        (self.end - self.start) * SECTOR
    }
}

struct Layout {
    mbr: Vec<u8>,
    /// Both copies of the GPT.
    gpt: Option<(gpt::Copy, gpt::Copy)>,
    parts: Vec<Part>,
    extended: Option<(u64, u64)>,
    /// Sectors that partitions may use.
    first: u64,
    end: u64,
    last: u64,
    size: u64,
}

fn extended(ty: u8) -> bool {
    matches!(ty, 0x05 | 0x0F | 0x85)
}

impl Layout {
    fn read(src: &dyn BlockSource) -> Result<Self> {
        let last = (src.size() / SECTOR).saturating_sub(1);
        ensure!(last >= 4096, "the disk is too small");
        if lost::probe(src, 0).is_some() {
            bail!("this drive holds one volume and no partition table, so there are no partitions to change");
        }
        let mbr = src.read_full(0, 512)?;
        ensure!(
            mbr[510..512] == [0x55, 0xAA],
            "this drive has no partition table, or a damaged one. Run `diskwitness repair check` first"
        );
        if src.read_full(4096, 8)? == *b"EFI PART" && src.read_full(512, 8)? != *b"EFI PART" {
            bail!("this disk uses 4096-byte sectors, which is not supported yet");
        }
        let t = rx_partition::read_table(src)?;
        if let Some(w) = t.warnings.first() {
            bail!("the partition table has a problem ({w}). Run `diskwitness repair check` first");
        }
        let entries: Vec<&[u8]> = mbr[446..510].chunks(16).collect();
        let mut l = Self {
            gpt: None,
            parts: Vec::new(),
            extended: None,
            first: 1,
            // An MBR counts sectors in 32 bits.
            end: (last + 1).min(u32::MAX as u64),
            last,
            size: src.size(),
            mbr: mbr.clone(),
        };
        if entries.iter().any(|e| e[4] == 0xEE) {
            ensure!(
                entries.iter().all(|e| matches!(e[4], 0 | 0xEE)),
                "this drive mixes two kinds of partition table, which is not supported"
            );
            let copy = |lba| gpt::read_copy(src, lba).filter(|c| c.array_ok);
            let (Some(p), Some(b)) = (copy(1), copy(last)) else {
                bail!("one copy of the partition table is damaged or not at the end of the disk. Run `diskwitness repair check` first");
            };
            let (h, k) = (&p.header, &b.header);
            let sectors = p.array.len() as u64 / SECTOR;
            l.first = le64(&h.raw, 40);
            l.end = h.last_usable.saturating_add(1);
            // Sizes and limits must agree, and the lists must lie outside the
            // space for partitions.
            let sane = p.array == b.array
                && h.raw[40..72] == k.raw[40..72]
                && h.raw[80..92] == k.raw[80..92]
                && (h.alt_lba, k.alt_lba) == (last, 1)
                && h.entries_lba >= 2
                && h.entries_lba
                    .checked_add(sectors)
                    .is_some_and(|e| e <= l.first)
                && k.entries_lba >= l.end
                && k.entries_lba
                    .checked_add(sectors)
                    .is_some_and(|e| e <= last)
                && l.first < l.end;
            ensure!(sane, "the two copies of the partition table do not agree. Run `diskwitness repair check` first");
            l.gpt = Some((p, b));
        } else {
            let mut ext = entries.iter().filter(|e| extended(e[4]));
            if let Some(e) = ext.next() {
                let start = le32(e, 8) as u64;
                l.extended = Some((start, start + le32(e, 12) as u64));
            }
            ensure!(
                ext.next().is_none(),
                "this drive has two extended partitions, which is not supported"
            );
        }
        for p in &t.partitions {
            let end = p.start_lba.checked_add(p.sectors);
            let Some(end) = end.filter(|&e| p.start_lba >= l.first && e <= l.end) else {
                bail!(
                    "partition {} reaches outside the space for partitions",
                    p.index
                );
            };
            let slot = if l.gpt.is_some() {
                Some(p.index - 1)
            } else {
                entries.iter().position(|e| {
                    !extended(e[4])
                        && e[4] != 0
                        && (le32(e, 8) as u64, le32(e, 12) as u64) == (p.start_lba, p.sectors)
                })
            };
            if p.type_id == MOVING || p.type_id == format!("0x{MOVING_MBR:02X}") {
                bail!("a partition move on this drive was interrupted. Finish it with `diskwitness repair resume` or take it back with `diskwitness repair undo`, using its journal");
            }
            l.parts.push(Part {
                index: p.index,
                start: p.start_lba,
                end,
                type_id: p.type_id.clone(),
                name: p.name.clone(),
                active: p.bootable,
                slot,
            });
        }
        ensure!(!l.parts.is_empty(), "there are no partitions on this drive");
        for (i, p) in l.parts.iter().enumerate() {
            let clash = l.parts[..i]
                .iter()
                .any(|o| o.start < p.end && p.start < o.end);
            let inside = l.extended.is_some_and(|(s, e)| s < p.end && p.start < e);
            ensure!(
                !clash && inside == p.slot.is_none(),
                "partition {} overlaps another one, so nothing can be changed safely",
                p.index
            );
        }
        Ok(l)
    }

    fn part(&self, index: usize) -> Result<(&Part, usize)> {
        let p = self.parts.iter().find(|p| p.index == index);
        let p = p.with_context(|| {
            format!("there is no partition {index}; `diskwitness info` lists them")
        })?;
        let slot = p.slot.context("this partition lies inside an extended partition; changing those is not supported yet. Converting the drive to GPT makes it an ordinary one")?;
        ensure!(
            !SHARED.contains(&p.type_id.as_str()),
            "partition {index} belongs to a dynamic disk or an array, which is not supported"
        );
        Ok((p, slot))
    }

    /// The free space around a partition, itself included.
    fn room(&self, p: &Part) -> (u64, u64) {
        let (mut from, mut to) = (self.first, self.end);
        let others = self.parts.iter().filter(|o| o.index != p.index);
        for (s, e) in others.map(|o| (o.start, o.end)).chain(self.extended) {
            if e <= p.start {
                from = from.max(e);
            } else {
                to = to.min(s);
            }
        }
        (from, to)
    }

    fn is_free(&self, p: &Part, start: u64, end: u64) -> bool {
        let others = self.parts.iter().filter(|o| o.index != p.index);
        start >= self.first
            && end <= self.end
            && !others
                .map(|o| (o.start, o.end))
                .chain(self.extended)
                .any(|(s, e)| s < end && start < e)
    }

    /// The table: the partition list of a GPT, or sector 0.
    fn table(&self) -> &[u8] {
        self.gpt.as_ref().map_or(&self.mbr, |(p, _)| &p.array)
    }

    /// The table with one partition at another place.
    fn with(&self, slot: usize, start: u64, end: u64, moving: bool) -> Vec<u8> {
        let mut t = self.table().to_vec();
        if let Some((p, _)) = &self.gpt {
            let n = p.header.entry_size as usize;
            let e = &mut t[slot * n..(slot + 1) * n];
            if moving {
                let id: Vec<u8> = e[16..32].to_vec();
                e[..16].copy_from_slice(&lost::guid(MOVING));
                // Another id, so that nothing finds the partition by it.
                e[16..32].copy_from_slice(&lost::derived_guid(&[b"moving", &id]));
                // Hidden, and no drive letter.
                e[48..56].copy_from_slice(&(3u64 << 62).to_le_bytes());
                name(e, "Unfinished move (DiskWitness)");
            }
            e[32..40].copy_from_slice(&start.to_le_bytes());
            e[40..48].copy_from_slice(&(end - 1).to_le_bytes());
        } else {
            let e = &mut t[446 + slot * 16..462 + slot * 16];
            if moving {
                e[0] = 0;
                e[4] = MOVING_MBR;
            }
            mbr_place(e, start, end);
        }
        t
    }

    /// The writes that turn one table into another. The backup goes first, so
    /// that one valid copy exists at every moment.
    fn patches(&self, old: &[u8], new: &[u8]) -> Vec<Patch> {
        let Some((p, b)) = &self.gpt else {
            return vec![Patch {
                offset: 0,
                what: "partition table (sector 0)".into(),
                old: old.to_vec(),
                new: new.to_vec(),
            }];
        };
        let mut out = Vec::new();
        for (c, which) in [(b, "backup"), (p, "main")] {
            out.push(Patch {
                offset: c.header.entries_lba * SECTOR,
                what: format!("{which} partition list"),
                old: old.to_vec(),
                new: new.to_vec(),
            });
            out.push(Patch {
                offset: c.header.my_lba * SECTOR,
                what: format!("{which} partition table header"),
                old: lost::header_for(&c.header, old),
                new: lost::header_for(&c.header, new),
            });
        }
        out
    }
}

/// Place and size in an MBR entry; the old cylinder fields say "not used".
fn mbr_place(e: &mut [u8], start: u64, end: u64) {
    e[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    e[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    e[8..12].copy_from_slice(&(start as u32).to_le_bytes());
    e[12..16].copy_from_slice(&((end - start) as u32).to_le_bytes());
}

fn name(entry: &mut [u8], text: &str) {
    entry[56..128].fill(0);
    for (i, c) in text.encode_utf16().take(35).enumerate() {
        entry[56 + i * 2..58 + i * 2].copy_from_slice(&c.to_le_bytes());
    }
}

fn size(n: u64) -> String {
    match n {
        0..10_000_000 => format!("{:.2} MB", n as f64 / 1e6),
        10_000_000..1_000_000_000 => format!("{:.0} MB", n as f64 / 1e6),
        _ => format!("{:.2} GB", n as f64 / 1e9),
    }
}

/// Read a size like `170MB`, `1.5 GB`, `64MiB` or `1048576`. KB, MB, GB and TB
/// count in thousands, as sizes are shown everywhere in the app; KiB, MiB, GiB
/// and TiB count in 1024s. Sizes with a unit are rounded up to a whole MiB,
/// where partitions usually start and end; plain bytes are taken exactly.
pub fn parse_size(text: &str) -> Result<u64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let unit = unit.trim().to_ascii_uppercase();
    let wrong =
        || format!("'{text}' is not a size; write bytes, or a number with MB, GB, MiB or GiB");
    if matches!(unit.as_str(), "" | "B") {
        return number.parse().with_context(wrong);
    }
    let power = unit
        .chars()
        .next()
        .and_then(|c| "KMGT".find(c))
        .with_context(wrong)? as i32
        + 1;
    // The first letter is one byte long here.
    let base: f64 = match &unit[1..] {
        "B" => 1000.0,
        "IB" => 1024.0,
        _ => bail!(wrong()),
    };
    let n: f64 = number.parse().with_context(wrong)?;
    let mib = (n * base.powi(power) / MIB as f64).ceil();
    ensure!(mib < (1u64 << 40) as f64, wrong());
    Ok(mib as u64 * MIB)
}

fn describe(p: &Part, v: &Volume) -> String {
    let label = match (v.label.as_str(), p.name.as_str()) {
        ("", "") => String::new(),
        ("", name) | (name, _) => format!(" “{name}”"),
    };
    format!("partition {} ({}{label}, {})", p.index, v.fs, size(p.len()))
}

fn volume_of(src: &dyn BlockSource, p: &Part) -> Result<Volume> {
    volume::check(src, p.offset(), p.len())
        .with_context(|| format!("partition {} cannot be changed", p.index))
}

const BACKUP: &str = "Have a backup of files you cannot lose. Keep the drive connected and the computer powered until this is finished.";

// ------------------------------------------------------------ convert

/// Every partition must hold something known and healthy, or nothing at all.
fn check_all(src: &dyn BlockSource, l: &Layout) -> Result<Vec<Option<Volume>>> {
    l.parts
        .iter()
        .map(|p| {
            if SHARED.contains(&p.type_id.as_str()) {
                bail!(
                    "partition {} belongs to a dynamic disk or an array, which cannot be converted",
                    p.index
                );
            }
            if p.type_id == MSR || volume::blank(src, p.offset(), p.len())? {
                return Ok(None);
            }
            volume_of(src, p).map(Some)
        })
        .collect()
}

fn to_gpt(src: &dyn BlockSource, l: &Layout) -> Result<Change> {
    ensure!(l.gpt.is_none(), "this drive already uses GPT");
    let vols = check_all(src, l)?;
    let mut array = vec![0u8; 128 * 128];
    ensure!(l.parts.len() <= 128, "there are too many partitions");
    for (e, (p, v)) in array.chunks_mut(128).zip(l.parts.iter().zip(&vols)) {
        ensure!(
            p.start >= 34,
            "partition {} starts too close to the start of the drive to leave room for a GPT; move it first",
            p.index
        );
        ensure!(
            p.end <= l.last - 32,
            "partition {} reaches too close to the end of the drive to leave room for a GPT; make it a little smaller first",
            p.index
        );
        let ty = match p.type_id.as_str() {
            "0x01" | "0x04" | "0x06" | "0x07" | "0x0B" | "0x0C" | "0x0E" => BASIC,
            "0x27" => RECOVERY,
            "0x82" => SWAP,
            "0x83" => LINUX,
            "0xEF" => EFI,
            other => bail!(
                "partition {} has type {other}, which has no known counterpart on a GPT drive",
                p.index
            ),
        };
        e[..16].copy_from_slice(&lost::guid(ty));
        e[16..32].copy_from_slice(&lost::derived_guid(&[
            b"partition",
            &l.mbr,
            &p.start.to_le_bytes(),
            &l.size.to_le_bytes(),
        ]));
        e[32..40].copy_from_slice(&p.start.to_le_bytes());
        e[40..48].copy_from_slice(&(p.end - 1).to_le_bytes());
        // Remember which one an old BIOS would start from.
        e[48] = if p.active { 4 } else { 0 };
        name(e, v.as_ref().map_or("", |v| &v.label));
    }
    let writes = lost::write_new_gpt(src, array, &l.mbr, l.last)?;
    let mut warnings = vec![
        "If a computer starts from this drive, it may no longer do so: a GPT drive needs UEFI and an EFI partition with startup files, which this does not create. Use it for data drives.".to_string(),
        "Windows XP and some old devices, TVs and cameras cannot read GPT drives.".into(),
        BACKUP.into(),
    ];
    if writes[..4].iter().any(|w| w.old.iter().any(|&b| b != 0)) {
        warnings.insert(1, "The space a GPT needs holds something now, usually a startup program (such as GRUB) or the rest of an older table. It is replaced; undo brings it back.".into());
    }
    let mut steps = vec![format!(
        "List the {} partition(s) in a new GPT, at the start and at the end of the drive",
        l.parts.len()
    )];
    if l.parts.iter().any(|p| p.slot.is_none()) {
        steps.push("Partitions inside the extended partition become ordinary ones".into());
    }
    steps.push("Only the partition table is written; volumes and files stay where they are".into());
    Ok(Change {
        id: "to-gpt".into(),
        title: "Convert the partition table from MBR to GPT".into(),
        steps,
        warnings,
        disk_size: l.size,
        stages: vec![Stage::Write(writes.into_iter().map(Patch::from).collect())],
        fit: None,
    })
}

fn to_mbr(src: &dyn BlockSource, l: &Layout) -> Result<Change> {
    let (main, backup) = l.gpt.as_ref().context("this drive already uses MBR")?;
    let vols = check_all(src, l)?;
    let mut parts: Vec<(&Part, &Option<Volume>)> = l.parts.iter().zip(&vols).collect();
    let all = parts.len();
    parts.retain(|(p, _)| p.type_id != MSR);
    let reserved = all - parts.len();
    ensure!(!parts.is_empty(), "there are no partitions to convert");
    ensure!(
        parts.len() <= 4,
        "this drive has {} partitions and an MBR holds only four",
        parts.len()
    );
    parts.sort_by_key(|(p, _)| p.start);
    let mut new = l.mbr.clone();
    new[446..510].fill(0);
    if le32(&new, 440) == 0 {
        let id = lost::derived_guid(&[b"disk", &main.header.raw[56..72]]);
        new[440..444].copy_from_slice(&id[..4]);
    }
    let mut active = false;
    for (e, (p, v)) in new[446..510].chunks_mut(16).zip(&parts) {
        ensure!(
            p.end <= u32::MAX as u64,
            "partition {} lies beyond the first 2 TB, where an MBR cannot reach",
            p.index
        );
        let fs = v.as_ref().map_or("", |v| v.fs);
        e[4] = match p.type_id.as_str() {
            BASIC => match fs {
                "FAT32" => 0x0C,
                "FAT16" => 0x0E,
                "FAT12" => 0x01,
                "ext2" | "ext3" | "ext4" => 0x83,
                _ => 0x07,
            },
            RECOVERY => 0x27,
            EFI => 0xEF,
            SWAP => 0x82,
            t if t == LINUX || LINUX_TOO.contains(&t) => 0x83,
            other => bail!(
                "partition {} has type {other}, which has no known counterpart on an MBR drive",
                p.index
            ),
        };
        if p.active && !active {
            e[0] = 0x80;
            active = true;
        }
        mbr_place(e, p.start, p.end);
    }
    // Sector 0 decides which table counts. The headers go afterwards, so that
    // nothing takes the old table for a live one.
    let mut writes = vec![Patch {
        offset: 0,
        what: "partition table (sector 0)".into(),
        old: l.mbr.clone(),
        new,
    }];
    for (c, which) in [(main, "main"), (backup, "backup")] {
        writes.push(Patch {
            offset: c.header.my_lba * SECTOR,
            what: format!("{which} GPT header (removed)"),
            old: c.header.raw.clone(),
            new: vec![0; 512],
        });
    }
    let mut steps = vec![format!(
        "List the {} partition(s) in sector 0 and remove the GPT headers",
        parts.len()
    )];
    if reserved > 0 {
        steps.push("Leave out the Microsoft Reserved partition, which holds no files and has no use on an MBR drive".into());
    }
    steps.push("Only the partition table is written; volumes and files stay where they are".into());
    Ok(Change {
        id: "to-mbr".into(),
        title: "Convert the partition table from GPT to MBR".into(),
        steps,
        warnings: vec![
            "If a computer starts from this drive, it may no longer do so: most computers made since 2012 expect a GPT.".into(),
            "Partition names and ids are not kept, because an MBR has no place for them. An MBR drive can hold four partitions and use 2 TB.".into(),
            BACKUP.into(),
        ],
        disk_size: l.size,
        stages: vec![Stage::Write(writes)],
        fit: None,
    })
}

// ------------------------------------------------------------ resize

fn resize(src: &dyn BlockSource, l: &Layout, index: usize, to: Size) -> Result<Change> {
    let (p, slot) = l.part(index)?;
    let v = volume_of(src, p)?;
    let (_, limit) = l.room(p);
    let len = match to {
        Size::Min => v.len,
        Size::Max => {
            // End on a round place, like other tools, if that is still a gain.
            let round = limit / 2048 * 2048;
            let end = if round > p.end { round } else { limit };
            (end - p.start) * SECTOR
        }
        Size::Bytes(n) => n,
    };
    ensure!(
        len > 0 && len.is_multiple_of(SECTOR),
        "the size must be a multiple of 512 bytes"
    );
    ensure!(
        len >= v.len,
        "the {} volume needs {} bytes, and making the volume itself smaller is not supported. Shrink the volume with its own system first (Windows: Disk Management; Linux: resize2fs), then try again",
        v.fs,
        v.len
    );
    let most = (limit - p.start) * SECTOR;
    ensure!(
        len <= most,
        "there is only room for {most} bytes before the next partition or the end of the drive"
    );
    ensure!(len != p.len(), "the partition already has that size");
    let grow = len > p.len();
    let new = l.with(slot, p.start, p.start + len / SECTOR, false);
    let mut steps = vec![format!(
        "Move the end of the partition from {} to {} bytes on the drive",
        p.offset() + p.len(),
        p.offset() + len
    )];
    let mut writes = Vec::new();
    if v.fs == "NTFS" {
        // Windows and repair tools look for the spare boot sector in the last
        // sector of the partition. That lies outside the volume. It is written
        // first, so the table never points to an end without one.
        let at = p.offset() + len - SECTOR;
        let (old, new) = (src.read_full(at, 512)?, src.read_full(p.offset(), 512)?);
        if old != new {
            writes.push(Patch {
                offset: at,
                what: "NTFS spare boot sector".into(),
                old,
                new,
            });
            steps.push("Put NTFS's spare boot sector at the new end".into());
        }
    }
    writes.extend(l.patches(l.table(), &new));
    steps.push("The volume and its files are not touched".into());
    let mut warnings = vec![BACKUP.to_string()];
    if grow {
        warnings.insert(0, "The volume inside keeps its size for now. To use the new space, let its own system extend it (Windows: `extend filesystem` in diskpart; Linux ext4: resize2fs).".into());
        warnings.insert(1, "Files that were deleted from the space that is added can no longer be recovered once it is used.".into());
    }
    Ok(Change {
        id: format!("resize-{index}"),
        title: format!(
            "{} {} to {}",
            if grow { "Extend" } else { "Shorten" },
            describe(p, &v),
            size(len)
        ),
        steps,
        warnings,
        disk_size: l.size,
        stages: vec![Stage::Write(writes)],
        fit: Some(Fit {
            at: p.offset(),
            old_len: p.len(),
            new_len: len,
        }),
    })
}

// ------------------------------------------------------------ move

fn shift(src: &dyn BlockSource, l: &Layout, index: usize, to: u64) -> Result<Change> {
    let (p, slot) = l.part(index)?;
    ensure!(
        to.is_multiple_of(MIB),
        "the new place must be a multiple of 1 MiB (1048576 bytes)"
    );
    ensure!(to != p.offset(), "the partition is already there");
    let v = volume_of(src, p)?;
    let start = to / SECTOR;
    let end = start.checked_add(p.end - p.start);
    let Some(end) = end.filter(|&e| l.is_free(p, start, e)) else {
        let (from, until) = l.room(p);
        bail!(
            "the partition does not fit there. Around it, bytes {} to {} are free or its own, and it is {} bytes long",
            from * SECTOR,
            until * SECTOR,
            p.len()
        );
    };
    let m = Move::new(p.offset(), to, p.len());
    ensure!(
        m.piece >= MIB / 4,
        "that is too short a distance to move safely in a reasonable time; choose a place at least 1 MiB away"
    );
    let new = l.with(slot, start, end, false);
    let mut stages = Vec::new();
    let mut steps = Vec::new();
    let mut before = l.table().to_vec();
    if m.overlaps() {
        // Halfway, neither place holds a whole volume. Until it is finished
        // the table shows an unknown partition over both, starting one sector
        // late so that nothing recognises a volume in it.
        let hidden = l.with(slot, p.start.min(start) + 1, p.end.max(end), true);
        stages.push(Stage::Write(l.patches(&before, &hidden)));
        before = hidden;
        steps.push("Hide the partition, so that no system opens it halfway".into());
    }
    steps.push(format!(
        "Copy its {} bytes from {} to {} in pieces of {}, checking each piece",
        p.len(),
        p.offset(),
        to,
        size(m.piece)
    ));
    let mut last = own_place(src, &v, p.offset(), to, p.len())?;
    if !last.is_empty() {
        steps.push("Record the new place in the volume's boot sectors".into());
    }
    last.extend(l.patches(&before, &new));
    steps.push("List the partition at its new place in the partition table".into());
    let mut warnings = vec![format!(
        "The free space from {} to {} is overwritten. Deleted files and lost partitions there cannot be recovered afterwards, not even with undo.",
        if m.overlaps() && to > p.offset() { p.offset() + p.len() } else { to },
        if m.overlaps() && to < p.offset() { p.offset() } else { to + p.len() },
    )];
    if m.overlaps() {
        warnings.push("The new place overlaps the old one. If this is interrupted, the partition cannot be used until you finish or undo it with the journal, so keep the journal safe.".into());
    }
    if m.piece < 8 * MIB {
        warnings.push("The distance is short, so this takes much longer than usual. Moving further is faster.".into());
    }
    warnings.push("If a computer starts from this drive, it may not find this partition afterwards and need its startup repaired.".into());
    warnings.push(BACKUP.into());
    stages.push(Stage::Copy(m));
    stages.push(Stage::Write(last));
    Ok(Change {
        id: format!("move-{index}"),
        title: format!("Move {} from {} to {}", describe(p, &v), p.offset(), to),
        steps,
        warnings,
        disk_size: l.size,
        stages,
        fit: None,
    })
}

/// Boot sectors that record where the volume starts, for the new place. Only
/// those that were right before are changed.
fn own_place(
    src: &dyn BlockSource,
    v: &Volume,
    from: u64,
    to: u64,
    len: u64,
) -> Result<Vec<Patch>> {
    let (old, new) = (from / SECTOR, to / SECTOR);
    let mut out = Vec::new();
    let mut patch = |at: u64, what: &str, old: Vec<u8>, new: Vec<u8>| {
        out.push(Patch {
            offset: to + at,
            what: what.into(),
            old,
            new,
        });
    };
    if v.fs == "exFAT" {
        for (at, what) in [
            (0, "exFAT boot region"),
            (12 * SECTOR, "exFAT backup boot region"),
        ] {
            let b = src.read_full(from + at, 12 * 512)?;
            if le64(&b, 64) == old {
                let mut n = b.clone();
                n[64..72].copy_from_slice(&new.to_le_bytes());
                let sum = boot::exfat_checksum(&n, 512).to_le_bytes();
                for c in n[11 * 512..].chunks_mut(4) {
                    c.copy_from_slice(&sum);
                }
                patch(at, what, b, n);
            }
        }
        return Ok(out);
    }
    if !matches!(v.fs, "NTFS" | "FAT12" | "FAT16" | "FAT32") {
        return Ok(out);
    }
    let main = src.read_full(from, 512)?;
    let moved = |b: &[u8]| {
        let mut n = b.to_vec();
        if le32(b, 28) as u64 == old && new <= u32::MAX as u64 {
            n[28..32].copy_from_slice(&(new as u32).to_le_bytes());
        }
        n
    };
    let mut copies = vec![(0, "boot sector")];
    if v.fs == "NTFS" {
        // Its spare belongs in the last sector of the partition. An older one
        // may lie right behind the volume.
        let b = src.read_full(from + len - SECTOR, 512)?;
        let n = moved(&main);
        if b != n {
            patch(len - SECTOR, "NTFS spare boot sector", b, n);
        }
        if v.len < len {
            copies.push((v.len - SECTOR, "older spare boot sector"));
        }
    } else if v.fs == "FAT32" {
        let at = le16(&main, 50) as u64 * SECTOR;
        if at > 0 && at < v.len {
            copies.push((at, "spare boot sector"));
        }
    }
    for (at, what) in copies {
        let b = src.read_full(from + at, 512)?;
        let n = moved(&b);
        let same_kind = b[3..14] == main[3..14] && b[510..512] == [0x55, 0xAA];
        if same_kind && b != n {
            patch(at, &format!("{} {what}", v.fs), b, n);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::tests::swap;
    use rx_media::FileSource;

    const DISK: u64 = 16 * MIB;

    /// An MBR disk with a swap area of `mib` MiB at 4 MiB and one at 14 MiB.
    fn disk(mib: u64) -> Vec<u8> {
        let mut d = vec![0u8; DISK as usize];
        for (i, (at, len)) in [(4, mib), (14, 1)].into_iter().enumerate() {
            let e = &mut d[446 + i * 16..462 + i * 16];
            e[4] = 0x82;
            mbr_place(e, at * 2048, (at + len) * 2048);
            let (at, len) = ((at * MIB) as usize, (len * MIB) as usize);
            for (j, b) in d[at + 8192..at + len].iter_mut().enumerate() {
                *b = (j / 977 + j) as u8;
            }
            swap(&mut d, at, len);
        }
        d[510..512].copy_from_slice(&[0x55, 0xAA]);
        d
    }

    struct Bench {
        dir: tempfile::TempDir,
        path: String,
    }

    impl Bench {
        fn new(d: &[u8]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("disk.img");
            std::fs::write(&path, d).unwrap();
            Self {
                path: path.to_str().unwrap().into(),
                dir,
            }
        }
        fn read(&self) -> Vec<u8> {
            std::fs::read(&self.path).unwrap()
        }
        fn run(&self, op: Op) -> Result<Outcome> {
            let c = preview(&self.path, &op)?;
            apply(
                &self.path,
                &op,
                &c,
                &self.dir.path().join("j"),
                &mut |_, _| {},
            )
        }
        fn undo(&self, o: &Outcome) {
            assert!(change::is_journal(&o.journal));
            change::undo(&o.journal, None, &mut |_, _| {}).unwrap();
        }
        fn parts(&self) -> Vec<(u64, u64)> {
            let t = rx_partition::read_table(&FileSource::open(&self.path).unwrap()).unwrap();
            assert!(t.warnings.is_empty(), "{:?}", t.warnings);
            t.partitions
                .iter()
                .map(|p| (p.offset() / MIB, p.len() / MIB))
                .collect()
        }
    }

    #[test]
    fn converts_there_and_back_and_undoes() {
        let d = disk(3);
        let b = Bench::new(&d);
        let first = b.run(Op::ToGpt).unwrap();
        assert_eq!(b.parts(), [(4, 3), (14, 1)]);
        assert!(crate::diagnose(&FileSource::open(&b.path).unwrap()).is_empty());
        assert!(b.run(Op::ToGpt).is_err());
        let gpt = b.read();
        let second = b.run(Op::ToMbr).unwrap();
        assert_eq!(b.parts(), [(4, 3), (14, 1)]);
        let mbr = b.read();
        assert_eq!(mbr[446..512], d[446..512]);
        b.undo(&second);
        assert_eq!(b.read(), gpt);
        b.undo(&first);
        assert_eq!(b.read(), d);
    }

    #[test]
    fn moves_with_and_without_overlap() {
        let d = disk(3);
        let vol = |b: &[u8], at: u64| b[(at * MIB) as usize..((at + 3) * MIB) as usize].to_vec();
        for gpt in [false, true] {
            for to in [1, 3, 5, 8, 11] {
                let b = Bench::new(&d);
                if gpt {
                    b.run(Op::ToGpt).unwrap();
                }
                let before = b.read();
                let done = b
                    .run(Op::Move {
                        index: 1,
                        to: to * MIB,
                    })
                    .unwrap();
                let after = b.read();
                assert_eq!(b.parts(), [(to, 3), (14, 1)]);
                assert!(vol(&after, to) == vol(&d, 4), "contents moved to {to}");
                b.undo(&done);
                let back = b.read();
                assert_eq!(b.parts(), [(4, 3), (14, 1)]);
                assert!(vol(&back, 4) == vol(&d, 4), "contents back from {to}");
                assert_eq!(back[..MIB as usize], before[..MIB as usize]);
                assert!(change::undo(&done.journal, None, &mut |_, _| {}).is_err());
            }
        }
        let b = Bench::new(&d);
        for to in [0, 12, 13, 14, 15, 16, u64::MAX / MIB] {
            assert!(
                b.run(Op::Move {
                    index: 1,
                    to: to * MIB
                })
                .is_err(),
                "{to}"
            );
        }
        assert!(b
            .run(Op::Move {
                index: 1,
                to: 5 * MIB + 512
            })
            .is_err());
        assert!(b
            .run(Op::Move {
                index: 3,
                to: 5 * MIB
            })
            .is_err());
        assert!(b.read() == d, "refusals write nothing");
    }

    #[test]
    fn resizes_over_free_space_only() {
        let d = disk(3);
        let b = Bench::new(&d);
        let size = |size| Op::Resize { index: 1, size };
        let grown = b.run(size(Size::Max)).unwrap();
        assert_eq!(b.parts(), [(4, 10), (14, 1)]);
        assert!(b.run(size(Size::Bytes(11 * MIB))).is_err());
        assert!(b.run(size(Size::Bytes(2 * MIB))).is_err());
        let cut = b.run(size(Size::Min)).unwrap();
        assert_eq!(b.parts(), [(4, 3), (14, 1)]);
        b.undo(&cut);
        // A volume that now fills the new space must not be cut off by undo.
        let mut now = b.read();
        swap(&mut now, 4 * MIB as usize, 10 * MIB as usize);
        std::fs::write(&b.path, &now).unwrap();
        let e = change::undo(&grown.journal, None, &mut |_, _| {}).unwrap_err();
        assert!(e.to_string().contains("no longer fit"), "{e}");
        assert!(b.read() == now);
    }

    #[test]
    fn reads_sizes() {
        for (text, want) in [
            ("1048577", 1048577),
            ("170MB", 163 * MIB), // 162.1 MiB
            ("64MiB", 64 * MIB),
            ("1.5 gib", 1536 * MIB),
            ("1GB", 954 * MIB),
        ] {
            assert_eq!(parse_size(text).unwrap(), want, "{text}");
        }
        for text in [
            "",
            "MB",
            "1.5",
            "1..5GB",
            "-1",
            "5 apples",
            "5M",
            "5é",
            "é",
            "9999999999TB",
        ] {
            assert!(parse_size(text).is_err(), "{text}");
        }
    }

    #[test]
    fn an_unfinished_move_blocks_other_changes() {
        let d = disk(3);
        let b = Bench::new(&d);
        let src = FileSource::open(&b.path).unwrap();
        let l = Layout::read(&src).unwrap();
        drop(src);
        let hidden = l.with(0, 4 * 2048 + 1, 8 * 2048, true);
        let mut now = d.clone();
        now[..512].copy_from_slice(&hidden);
        std::fs::write(&b.path, &now).unwrap();
        for op in [
            Op::ToGpt,
            Op::Move {
                index: 2,
                to: 9 * MIB,
            },
        ] {
            let e = preview(&b.path, &op).unwrap_err().to_string();
            assert!(e.contains("was interrupted"), "{e}");
        }
    }

    #[test]
    fn damaged_tables_do_not_panic() {
        let good = Bench::new(&disk(3));
        good.run(Op::ToGpt).unwrap();
        for base in [disk(3), good.read()] {
            let mut seed = 1u64;
            for _ in 0..400 {
                let mut d = base.clone();
                for _ in 0..3 {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    let at = [446, 512, 1024, DISK - 512, 4 * MIB, 4 * MIB + 1024]
                        [(seed >> 40) as usize % 6] as usize;
                    d[at + (seed >> 50) as usize % 66] = (seed >> 30) as u8;
                }
                let src = rx_media::MemSource {
                    name: "d".into(),
                    data: d,
                };
                for op in [
                    Op::ToGpt,
                    Op::ToMbr,
                    Op::Resize {
                        index: 1,
                        size: Size::Max,
                    },
                    Op::Move {
                        index: 1,
                        to: 9 * MIB,
                    },
                ] {
                    let _ = plan(&src, &op);
                }
            }
        }
    }
}
