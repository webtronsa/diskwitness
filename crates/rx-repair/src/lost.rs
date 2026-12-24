//! Lost partitions: find volumes the partition table no longer lists, and put
//! them back.
//!
//! A volume only counts as found when the structures it points to are really
//! there (the MFT, the FAT, the root inode, the second volume header, a
//! checksummed APFS block), and its length comes from the volume itself.
//! [`plan`] turns chosen volumes into one ordinary repair [`Plan`], so adding
//! them goes through the same preview, journal, verify and undo as any repair.
//! Only the partition table is written, never the volumes.

use crate::boot::{exfat_region_ok, structures_ok};
use crate::gpt::{self, Header};
use crate::{le16, le32, le64, Plan, Severity, Write};
use anyhow::{bail, Result};
use rx_fs::bootsector::{identify, FsKind};
use rx_media::{BlockSource, SECTOR};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const STEP: u64 = 1 << 20;
/// Old disks start partitions on a "track" boundary.
const TRACK: u64 = 63 * SECTOR;
/// Old disks space partitions in whole "cylinders".
const CYLINDER: u64 = 255 * TRACK;
/// macOS leaves this much free space after each volume.
const MAC_GAP: u64 = 128 << 20;
const MSR: &str = "E3C9E316-0B5C-4DB8-817D-F92DF00215AE";

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The partition table already lists it.
    InTable,
    /// Not in the table, and nothing in the table uses its space.
    Lost,
    /// Something in the table now uses part of its space.
    Covered,
}

#[derive(Debug, Clone, Serialize)]
pub struct Volume {
    pub offset: u64,
    pub len: u64,
    pub fs: &'static str,
    pub label: String,
    pub status: Status,
    /// Overlaps another found volume: at most one of them is current.
    pub conflict: bool,
    /// Can be put back by [`plan`].
    pub restorable: bool,
    pub note: String,
    #[serde(skip)]
    mbr_type: u8,
    #[serde(skip)]
    gpt_type: &'static str,
    #[serde(skip)]
    sector: u32,
    /// Identity, to tell a volume from copies of its own header.
    #[serde(skip)]
    uuid: Vec<u8>,
}

impl Volume {
    fn end(&self) -> u64 {
        self.offset.saturating_add(self.len)
    }
    fn overlaps(&self, start: u64, end: u64) -> bool {
        self.offset < end && start < self.end()
    }
}

const BASIC: &str = "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7";
const LINUX: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";
const HFS: &str = "48465300-0000-11AA-AA11-00306543ECAC";
const APFS: &str = "7C3457EF-0000-11AA-AA11-00306543ECAC";

fn read(src: &dyn BlockSource, off: u64, len: usize) -> Option<Vec<u8>> {
    if off.checked_add(len as u64)? > src.size() {
        return None;
    }
    src.read_vec(off, len).ok().filter(|b| b.len() == len)
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}

fn text(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

/// Cheap test on the first bytes of a possible volume.
fn looks_like_volume(b: &[u8]) -> bool {
    b.len() >= 1536
        && ((b[510] == 0x55 && b[511] == 0xAA)
            || b[32..36] == *b"NXSB"
            || le16(b, 1024 + 56) == 0xEF53
            || matches!(&b[1024..1028], b"H+\0\x04" | b"HX\0\x05")
            || b.starts_with(b"XFSB")
            || &b[3..8] == b"ReFS\0")
}

/// Btrfs leaves the start of the volume alone; its header comes after 64 KiB.
const BTRFS_AT: usize = 64 << 10;

fn btrfs_header(b: &[u8]) -> bool {
    // Copies elsewhere record their own place.
    b.len() >= 72 && &b[64..72] == b"_BHRfS_M" && le64(b, 48) == BTRFS_AT as u64
}

/// Is there a real volume starting at `off`? Checks its structures.
pub(crate) fn probe(src: &dyn BlockSource, off: u64) -> Option<Volume> {
    let b = read(src, off, 4096)?;
    let v = btrfs(src, off);
    if v.is_none() && !looks_like_volume(&b) {
        return None;
    }
    let v = v
        .or_else(|| microsoft(src, off, &b))
        .or_else(|| ext(src, off, &b))
        .or_else(|| hfsplus(src, off, &b))
        .or_else(|| apfs(src, off, &b))
        .or_else(|| xfs(src, off, &b))
        .or_else(|| refs(src, off, &b))?;
    (v.len >= 64 * SECTOR && v.len.is_multiple_of(SECTOR) && v.end() <= src.size()).then_some(v)
}

fn volume(offset: u64, len: u64, fs: &'static str, mbr_type: u8, gpt_type: &'static str) -> Volume {
    Volume {
        offset,
        len,
        fs,
        label: String::new(),
        status: Status::Lost,
        conflict: false,
        restorable: false,
        note: String::new(),
        mbr_type,
        gpt_type,
        sector: SECTOR as u32,
        uuid: Vec::new(),
    }
}

fn microsoft(src: &dyn BlockSource, off: u64, b: &[u8]) -> Option<Volume> {
    let i = identify(b)?;
    let bps = i.bytes_per_sector as u64;
    let is_fat = !matches!(i.kind, FsKind::Ntfs | FsKind::ExFat);
    if (is_fat && !matches!(b[0], 0xEB | 0xE9)) || !structures_ok(src, off, b, &i) {
        return None;
    }
    let len = i.total_sectors.checked_mul(bps)?;
    let (fs, ty, len) = match i.kind {
        // NTFS keeps its backup boot sector just past the volume.
        FsKind::Ntfs => ("NTFS", 0x07, len.checked_add(bps)?),
        FsKind::ExFat => {
            if !exfat_region_ok(&read(src, off, 12 * bps as usize)?, bps as usize) {
                return None;
            }
            ("exFAT", 0x07, len)
        }
        FsKind::Fat32 => ("FAT32", 0x0C, len),
        FsKind::Fat16 => ("FAT16", 0x0E, len),
        FsKind::Fat12 => ("FAT12", 0x01, len),
    };
    let mut v = volume(off, len, fs, ty, BASIC);
    v.sector = i.bytes_per_sector;
    if is_fat && i.label_or_oem != "NO NAME" {
        v.label = i.label_or_oem;
    }
    Some(v)
}

fn ext(src: &dyn BlockSource, off: u64, b: &[u8]) -> Option<Volume> {
    let s = &b[1024..2048];
    // Copies of the superblock record which block group they sit in.
    if le16(s, 56) != 0xEF53 || le32(s, 24) > 6 || le16(s, 90) != 0 {
        return None;
    }
    let bs = 1024u64 << le32(s, 24);
    let wide = le32(s, 96) & 0x80 != 0;
    let hi = if wide { le32(s, 0x150) as u64 } else { 0 };
    let blocks = le32(s, 4) as u64 | hi << 32;
    // The root directory must be where the first group descriptor says.
    let gd = read(src, off + (le32(s, 20) as u64 + 1) * bs, 512)?;
    let hi = if wide && le16(s, 254) >= 64 {
        le32(&gd, 40) as u64
    } else {
        0
    };
    let table = le32(&gd, 8) as u64 | hi << 32;
    if table == 0 || table >= blocks || blocks.checked_mul(bs).is_none_or(|n| n > src.size()) {
        return None;
    }
    let isize = if le32(s, 76) == 0 { 128 } else { le16(s, 88) } as u64;
    if !isize.is_power_of_two() || !(128..=bs).contains(&isize) {
        return None;
    }
    let root = off + table * bs + isize;
    let sec = read(src, root / SECTOR * SECTOR, 512)?;
    let at = (root % SECTOR) as usize;
    if le16(sec.get(at..at + 2)?, 0) & 0xF000 != 0x4000 {
        return None;
    }
    let name = match (le32(s, 92) & 4 != 0, le32(s, 96) & 0x40 != 0) {
        (_, true) => "ext4",
        (true, _) => "ext3",
        _ => "ext2",
    };
    let mut v = volume(off, blocks.checked_mul(bs)?, name, 0x83, LINUX);
    v.label = text(&s[120..136]);
    v.uuid = s[104..120].to_vec();
    Some(v)
}

fn hfsplus(src: &dyn BlockSource, off: u64, b: &[u8]) -> Option<Volume> {
    let h = &b[1024..1536];
    let bs = be32(h, 40);
    if !matches!(&h[0..4], b"H+\0\x04" | b"HX\0\x05")
        || !(512..=1 << 20).contains(&bs)
        || !bs.is_power_of_two()
    {
        return None;
    }
    let len = bs as u64 * be32(h, 44) as u64;
    // A second volume header sits 1024 bytes before the end.
    let alt = read(src, off + len.checked_sub(1024)?, 512)?;
    (alt[0..4] == h[0..4] && alt[40..48] == h[40..48]).then(|| volume(off, len, "HFS+", 0xAF, HFS))
}

fn apfs(src: &dyn BlockSource, off: u64, b: &[u8]) -> Option<Volume> {
    let bs = le32(b, 36);
    if b[32..36] != *b"NXSB" || !(4096..=65536).contains(&bs) || !bs.is_power_of_two() {
        return None;
    }
    let first = read(src, off, bs as usize)?;
    let ring = le64(&first, 112).checked_mul(bs as u64)?;
    let second = read(src, off.checked_add(ring)?, bs as usize)?;
    if !rx_fs::apfs::checksum_ok(&first) || !rx_fs::apfs::checksum_ok(&second) {
        return None;
    }
    let mut v = volume(
        off,
        le64(&first, 40).checked_mul(bs as u64)?,
        "APFS",
        0xAF,
        APFS,
    );
    v.uuid = first[72..88].to_vec();
    Some(v)
}

fn btrfs(src: &dyn BlockSource, off: u64) -> Option<Volume> {
    let at = off.checked_add(BTRFS_AT as u64)?;
    if !btrfs_header(&read(src, at, 512)?) {
        return None;
    }
    let s = read(src, at, 4096)?;
    // Type 0 is the usual checksum; the others are rare and not checked.
    if le16(&s, 196) == 0 && le32(&s, 0) != rx_media::vdisk::crc32c(&s[32..], 0..0) {
        return None;
    }
    // The size of this disk's share, for volumes spread over several disks.
    let mut v = volume(off, le64(&s, 209), "Btrfs", 0x83, LINUX);
    v.label = text(&s[299..555]);
    v.uuid = s[267..283].to_vec();
    Some(v)
}

fn xfs(src: &dyn BlockSource, off: u64, b: &[u8]) -> Option<Volume> {
    let bs = be32(b, 4);
    let sector = u16::from_be_bytes([b[102], b[103]]);
    if !b.starts_with(b"XFSB")
        || !(512..=65536).contains(&bs)
        || !bs.is_power_of_two()
        || !(512..=32768).contains(&sector)
        || !sector.is_power_of_two()
    {
        return None;
    }
    // Every group starts with a copy; the next sector says which group it is.
    let g = read(src, off + sector as u64, 512)?;
    if !g.starts_with(b"XAGF") || be32(&g, 8) != 0 {
        return None;
    }
    let blocks = u64::from_be_bytes(b[8..16].try_into().unwrap());
    let mut v = volume(off, blocks.checked_mul(bs as u64)?, "XFS", 0x83, LINUX);
    v.label = text(&b[108..120]);
    v.uuid = b[32..48].to_vec();
    Some(v)
}

fn refs(src: &dyn BlockSource, off: u64, b: &[u8]) -> Option<Volume> {
    if &b[3..8] != b"ReFS\0" || &b[16..20] != b"FSRS" {
        return None;
    }
    let (sector, per) = (le32(b, 32), le32(b, 36));
    if !matches!(sector, 512 | 4096) || !matches!(sector as u64 * per as u64, 4096 | 65536) {
        return None;
    }
    // The first real structure is always in cluster 30.
    let at = off + 30 * sector as u64 * per as u64;
    if !read(src, at, 512)?.starts_with(b"SUPB") {
        return None;
    }
    let len = le64(b, 24).checked_mul(sector as u64)?;
    let mut v = volume(off, len, "ReFS", 0x07, BASIC);
    v.sector = sector;
    Some(v)
}

// ------------------------------------------------------------ what is in use

/// Space the current table already uses.
struct Used {
    start: u64,
    end: u64,
    name: String,
    /// An empty placeholder Windows creates when it initialises a disk, often
    /// right on top of the first real partition. It never holds data.
    placeholder: bool,
    extended: bool,
}

fn used(src: &dyn BlockSource) -> Vec<Used> {
    let mut out: Vec<Used> = rx_partition::read_table(src)
        .unwrap_or_default()
        .partitions
        .iter()
        .filter(|p| p.type_id != "0xEE")
        .map(|p| Used {
            start: p.offset(),
            end: p.offset().saturating_add(p.len()),
            name: format!("partition {} ({})", p.index, p.type_name),
            placeholder: p.type_id == MSR,
            extended: false,
        })
        .collect();
    let mbr = read(src, 0, 512).unwrap_or_else(|| vec![0; 512]);
    if mbr[510..512] == [0x55, 0xAA] && !has_type(&mbr, 0xEE) {
        for e in mbr[446..510].as_chunks::<16>().0 {
            if matches!(e[4], 0x05 | 0x0F | 0x85) {
                let start = le32(e, 8) as u64 * SECTOR;
                out.push(Used {
                    start,
                    end: start + le32(e, 12) as u64 * SECTOR,
                    name: "the extended partition".into(),
                    placeholder: false,
                    extended: true,
                });
            }
        }
    }
    out
}

fn has_type(mbr: &[u8], ty: u8) -> bool {
    mbr[446..510].as_chunks::<16>().0.iter().any(|e| e[4] == ty)
}

fn classify(v: &mut Volume, used: &[Used]) {
    let cover = used
        .iter()
        .find(|u| !u.placeholder && v.overlaps(u.start, u.end));
    if used.iter().any(|u| u.start == v.offset && !u.placeholder) {
        v.status = Status::InTable;
    } else if v.offset == 0 {
        v.status = Status::InTable;
        v.note =
            "Fills the drive without a partition table, which is normal for some cards.".into();
    } else if let Some(u) = cover {
        v.status = Status::Covered;
        v.note = if u.extended {
            "Was inside the extended partition. Putting these back is not supported yet; recover its files instead.".into()
        } else {
            format!(
                "Its space now belongs to {}. Recover its files instead.",
                u.name
            )
        };
    } else {
        v.status = Status::Lost;
        v.restorable = v.sector as u64 == SECTOR && v.fs != "ReFS";
        if v.fs == "ReFS" {
            v.note =
                "Putting ReFS volumes back is not supported yet. Recover its files instead.".into();
        } else if !v.restorable {
            v.note = "This drive uses 4096-byte sectors, which restoring does not support yet. Recover its files instead.".into();
        }
    }
}

// ------------------------------------------------------------ find

/// Search a whole disk. Read-only. `progress` gets the position in bytes.
pub fn find(src: &dyn BlockSource, mut progress: impl FnMut(u64)) -> Vec<Volume> {
    let used = used(src);
    let mut seen = HashSet::new();
    let mut found: Vec<Volume> = Vec::new();
    let mut follow: Vec<u64> = vec![40 * SECTOR];
    for u in &used {
        follow.extend([u.start, u.end]);
    }
    let mut check = |off: u64, found: &mut Vec<Volume>, follow: &mut Vec<u64>| {
        if seen.insert(off) {
            if let Some(v) = probe(src, off) {
                // The next partition usually starts where this one ends.
                follow.extend([v.end(), v.end() + TRACK, v.end() + MAC_GAP]);
                found.push(v);
            }
        }
    };
    let mut scan = |base: u64, found: &mut Vec<Volume>, follow: &mut Vec<u64>| {
        let chunk = read(src, base, BTRFS_AT + 512);
        for at in [0, TRACK] {
            // An unreadable or short chunk is checked piece by piece.
            if chunk.as_ref().is_none_or(|c| {
                looks_like_volume(&c[at as usize..]) || (at == 0 && btrfs_header(&c[BTRFS_AT..]))
            }) {
                check(base + at, found, follow);
            }
        }
    };
    let mut cyl = CYLINDER;
    let mut off = 0;
    while off < src.size() {
        scan(off, &mut found, &mut follow);
        off += STEP;
        while cyl < off.min(src.size()) {
            scan(cyl, &mut found, &mut follow);
            cyl += CYLINDER;
        }
        progress(off.min(src.size()));
    }
    while let Some(o) = follow.pop() {
        check(o, &mut found, &mut follow);
    }

    found.sort_by_key(|v| (v.offset, std::cmp::Reverse(v.len)));
    // Volumes keep copies of their own header; those are not more volumes.
    let mut out: Vec<Volume> = Vec::new();
    for v in found {
        let copy = !v.uuid.is_empty()
            && out
                .iter()
                .any(|o| o.uuid == v.uuid && o.overlaps(v.offset, v.offset + 1));
        if !copy {
            out.push(v);
        }
    }
    for v in &mut out {
        classify(v, &used);
    }
    for i in 0..out.len() {
        let clash = out.iter().enumerate().any(|(j, o)| {
            i != j && o.status == Status::Lost && o.overlaps(out[i].offset, out[i].end())
        });
        if clash && out[i].status == Status::Lost {
            out[i].conflict = true;
            out[i].note =
                "Overlaps another volume found here, so only one of them can be current. Check which holds your files before choosing.".into();
        }
    }
    out
}

// ------------------------------------------------------------ plan

pub(crate) fn guid(text: &str) -> [u8; 16] {
    let h = hex::decode(text.replace('-', "")).expect("constant GUID");
    let mut g: [u8; 16] = h.try_into().expect("constant GUID");
    g[0..4].reverse();
    g[4..6].reverse();
    g[6..8].reverse();
    g
}

/// Partition and disk ids must be unique, but the preview and the repair must
/// agree, so they are derived from the content instead of being random.
pub(crate) fn derived_guid(seed: &[&[u8]]) -> [u8; 16] {
    let mut h = Sha256::new();
    for s in seed {
        h.update(s);
    }
    let mut g: [u8; 16] = h.finalize()[..16].try_into().unwrap();
    g[7] = g[7] & 0x0F | 0x40;
    g[8] = g[8] & 0x3F | 0x80;
    g
}

fn gpt_entry(src: &dyn BlockSource, v: &Volume) -> Vec<u8> {
    let mut e = vec![0u8; 128];
    e[0..16].copy_from_slice(&guid(v.gpt_type));
    let head = read(src, v.offset, 4096).unwrap_or_default();
    e[16..32].copy_from_slice(&derived_guid(&[
        &head,
        &v.offset.to_le_bytes(),
        &src.size().to_le_bytes(),
    ]));
    e[32..40].copy_from_slice(&(v.offset / SECTOR).to_le_bytes());
    e[40..48].copy_from_slice(&(v.end() / SECTOR - 1).to_le_bytes());
    let name = if v.label.is_empty() {
        format!("Restored {}", v.fs)
    } else {
        v.label.clone()
    };
    for (i, c) in name.encode_utf16().take(35).enumerate() {
        e[56 + i * 2..58 + i * 2].copy_from_slice(&c.to_le_bytes());
    }
    e
}

fn mbr_entry(v: &Volume) -> [u8; 16] {
    let mut e = [0u8; 16];
    // The old cylinder fields are set to "use the sector numbers instead".
    e[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    e[4] = v.mbr_type;
    e[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    e[8..12].copy_from_slice(&((v.offset / SECTOR) as u32).to_le_bytes());
    e[12..16].copy_from_slice(&((v.len / SECTOR) as u32).to_le_bytes());
    e
}

fn fits_mbr(v: &Volume) -> bool {
    v.offset / SECTOR <= u32::MAX as u64 && v.len / SECTOR <= u32::MAX as u64
}

/// Plan putting the volumes at `offsets` back into the partition table.
pub fn plan(src: &dyn BlockSource, offsets: &[u64]) -> Result<Plan> {
    if offsets.is_empty() {
        bail!("choose at least one lost partition");
    }
    if probe(src, 0).is_some() {
        bail!("this drive holds one volume and no partition table, so there is no table to add to");
    }
    let taken = used(src);
    let mut vols: Vec<Volume> = Vec::new();
    for &o in offsets {
        let Some(mut v) = probe(src, o) else {
            bail!("no intact volume starts at offset {o}; search the drive again");
        };
        classify(&mut v, &taken);
        if v.status == Status::InTable {
            bail!("the volume at offset {o} is already in the partition table");
        }
        if !v.restorable {
            bail!("the volume at offset {o} cannot be put back. {}", v.note);
        }
        if vols.iter().any(|x| x.overlaps(v.offset, v.end())) {
            bail!(
                "the volume at offset {o} overlaps another one you chose; choose only one of them"
            );
        }
        vols.push(v);
    }
    vols.sort_by_key(|v| v.offset);

    let sectors = src.size() / SECTOR;
    if sectors < 128 {
        bail!("the disk is too small");
    }
    let last = sectors - 1;
    let Some(mbr) = read(src, 0, 512) else {
        bail!("sector 0 cannot be read; image the drive and restore the partitions on the copy");
    };
    let signed = mbr[510..512] == [0x55, 0xAA];
    let live_mbr = gpt::mbr_in_use(&mbr);
    let copy = |lba| gpt::read_copy(src, lba).filter(|c| c.array_ok && !live_mbr);
    let (primary, backup) = (copy(1), copy(last));
    let (mut writes, how) = match (primary, backup) {
        (Some(p), Some(b)) if p.array == b.array => {
            (add_to_gpt(src, &vols, &p, &b)?, "the existing GPT")
        }
        (None, None) => {
            let hybrid = mbr[446..510].as_chunks::<16>().0.iter().any(|e| !matches!(e[4], 0 | 0xEE));
            if signed && hybrid && !live_mbr {
                bail!("this drive mixes two kinds of partition table and the main one is damaged; recover the files instead");
            }
            let was_gpt = !live_mbr
                && ((signed && has_type(&mbr, 0xEE)) || [1, last].iter().any(|&l| {
                    read(src, l * SECTOR, 512).is_some_and(|h| h[0..8] == *b"EFI PART")
                }));
            let empty = !signed || mbr[446..510].iter().all(|&x| x == 0);
            if was_gpt || (empty && (vols.len() > 4 || !vols.iter().all(fits_mbr))) {
                (new_gpt(src, &vols, &mbr, last)?, "a new GPT")
            } else {
                let how = if empty {
                    "a new MBR partition table"
                } else {
                    "the existing MBR partition table"
                };
                (vec![add_to_mbr(src, &vols, &mbr, signed)?], how)
            }
        }
        _ => bail!("the two copies of the partition table do not agree. Run Repair on this drive first, then search again"),
    };
    writes.retain(|w| w.bytes_changed > 0);
    let list = vols
        .iter()
        .map(|v| {
            let name = if v.label.is_empty() {
                String::new()
            } else {
                format!(" “{}”", v.label)
            };
            format!("{}{name}, {:.1} GB", v.fs, v.len as f64 / 1e9)
        })
        .collect::<Vec<_>>()
        .join("; ");
    Ok(Plan {
        id: "lost-partitions".into(),
        title: format!("Put back {} lost partition(s)", vols.len()),
        problem: format!("The partition table does not list: {list}. The volume(s) are still on the drive."),
        fix: format!("Add the volume(s) to {how}. Only the partition table is written; the volumes and their files are not touched. A drive you start a computer from may also need its startup files repaired."),
        severity: Severity::Critical,
        writes,
    })
}

fn add_to_mbr(src: &dyn BlockSource, vols: &[Volume], mbr: &[u8], signed: bool) -> Result<Write> {
    let mut new = mbr.to_vec();
    if !signed {
        new[446..510].fill(0);
        if le32(&new, 440) == 0 {
            let id = derived_guid(&[b"disk", &src.size().to_le_bytes(), &mbr_entry(&vols[0])]);
            new[440..444].copy_from_slice(&id[0..4]);
        }
        new[510..512].copy_from_slice(&[0x55, 0xAA]);
    }
    let mut slots = new[446..510]
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .filter(|e| e[4] == 0 || le32(&e[..], 12) == 0);
    for v in vols {
        if !fits_mbr(v) {
            bail!("the volume at offset {} is too far into the drive for an MBR partition table (2 TB limit)", v.offset);
        }
        let Some(slot) = slots.next() else {
            bail!("an MBR partition table holds only four partitions and there is no free place; recover the files instead");
        };
        *slot = mbr_entry(v);
    }
    Ok(Write::new(
        0,
        "MBR partition table (LBA 0)",
        mbr.to_vec(),
        new,
    ))
}

/// Header of `h` describing a changed partition list.
pub(crate) fn header_for(h: &Header, array: &[u8]) -> Vec<u8> {
    let mut t = h.clone();
    let crc = crc32fast::hash(&array[..h.array_bytes()]);
    t.raw[88..92].copy_from_slice(&crc.to_le_bytes());
    gpt::build(&t, h.my_lba, h.alt_lba, h.entries_lba)
}

fn add_to_gpt(
    src: &dyn BlockSource,
    vols: &[Volume],
    p: &gpt::Copy,
    b: &gpt::Copy,
) -> Result<Vec<Write>> {
    let h = &p.header;
    let (first, last) = (le64(&h.raw, 40) * SECTOR, (h.last_usable + 1) * SECTOR);
    let mut array = p.array.clone();
    let msr = guid(MSR);
    for v in vols {
        if v.offset < first || v.end() > last {
            bail!(
                "the volume at offset {} reaches into the space reserved for the partition table",
                v.offset
            );
        }
        let mut free = None;
        for e in array[..h.array_bytes()].chunks_exact_mut(h.entry_size as usize) {
            if e[0..16] == msr && v.overlaps(le64(e, 32) * SECTOR, (le64(e, 40) + 1) * SECTOR) {
                e.fill(0);
            }
            if free.is_none() && e[0..16] == [0; 16] {
                free = Some(e);
            }
        }
        let Some(e) = free else {
            bail!("the partition table has no free place");
        };
        e.fill(0);
        e[..128].copy_from_slice(&gpt_entry(src, v));
    }
    // Backup first: if power fails midway, the primary is still the old, valid one.
    Ok(vec![
        Write::new(
            b.header.entries_lba * SECTOR,
            "backup GPT partition list",
            b.array.clone(),
            array.clone(),
        ),
        Write::new(
            b.header.my_lba * SECTOR,
            "backup GPT header",
            b.header.raw.clone(),
            header_for(&b.header, &array),
        ),
        Write::new(
            h.entries_lba * SECTOR,
            "primary GPT partition list",
            p.array.clone(),
            array.clone(),
        ),
        Write::new(
            SECTOR,
            "primary GPT header (LBA 1)",
            h.raw.clone(),
            header_for(h, &array),
        ),
    ])
}

fn new_gpt(src: &dyn BlockSource, vols: &[Volume], mbr: &[u8], last: u64) -> Result<Vec<Write>> {
    let mut array = vec![0u8; 128 * 128];
    if vols.len() > 128 {
        bail!("too many partitions");
    }
    for (slot, v) in array.as_chunks_mut::<128>().0.iter_mut().zip(vols) {
        if v.offset < 34 * SECTOR || v.end() > (last - 32) * SECTOR {
            bail!(
                "the volume at offset {} reaches into the space a GPT needs",
                v.offset
            );
        }
        slot.copy_from_slice(&gpt_entry(src, v));
    }
    write_new_gpt(src, array, mbr, last)
}

/// Both copies of a new GPT holding `array` (128 places), and then sector 0,
/// which brings it into use.
pub(crate) fn write_new_gpt(
    src: &dyn BlockSource,
    array: Vec<u8>,
    mbr: &[u8],
    last: u64,
) -> Result<Vec<Write>> {
    let mut raw = vec![0u8; 512];
    raw[0..8].copy_from_slice(b"EFI PART");
    raw[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    raw[12..16].copy_from_slice(&92u32.to_le_bytes());
    raw[40..48].copy_from_slice(&34u64.to_le_bytes());
    raw[48..56].copy_from_slice(&(last - 33).to_le_bytes());
    raw[56..72].copy_from_slice(&derived_guid(&[b"disk", &array, &last.to_le_bytes()]));
    raw[80..84].copy_from_slice(&128u32.to_le_bytes());
    raw[84..88].copy_from_slice(&128u32.to_le_bytes());
    raw[88..92].copy_from_slice(&crc32fast::hash(&array).to_le_bytes());
    let t = Header::template(raw);
    let mut out = Vec::new();
    for (lba, what, new) in [
        (last - 32, "backup GPT partition list", array.clone()),
        (
            last,
            "backup GPT header",
            gpt::build(&t, last, 1, last - 32),
        ),
        (2, "primary GPT partition list", array.clone()),
        (1, "primary GPT header (LBA 1)", gpt::build(&t, 1, last, 2)),
        (0, "protective MBR (LBA 0)", gpt::protective_mbr(mbr, last)),
    ] {
        let Some(old) = read(src, lba * SECTOR, new.len()) else {
            bail!("the space for the {what} cannot be read; image the drive and work on the copy");
        };
        out.push(Write::new(lba * SECTOR, what, old, new));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boot::tests::fat32;
    use rx_media::MemSource;

    const V: u64 = 70_000; // sectors in a test volume
    const A: u64 = 2048;
    const B: u64 = 2048 * 40;

    fn mem(d: &[u8]) -> MemSource {
        MemSource {
            name: "d".into(),
            data: d.to_vec(),
        }
    }
    fn put(d: &mut [u8], lba: u64, b: &[u8]) {
        let o = (lba * SECTOR) as usize;
        d[o..o + b.len()].copy_from_slice(b);
    }
    /// Two FAT32 volumes and nothing else.
    fn blank_disk() -> Vec<u8> {
        let mut d = vec![0u8; 80 << 20];
        put(&mut d, A, &fat32(V));
        put(&mut d, B, &fat32(V));
        d
    }
    fn write(d: &mut [u8], p: &Plan) {
        for w in &p.writes {
            let o = w.offset as usize;
            assert_eq!(&d[o..o + w.len], &w.old[..]);
            d[o..o + w.len].copy_from_slice(&w.new);
        }
    }
    fn starts(d: &[u8]) -> Vec<(u64, u64)> {
        let t = rx_partition::read_table(&mem(d)).unwrap();
        assert!(t.warnings.is_empty(), "{:?}", t.warnings);
        t.partitions
            .iter()
            .map(|p| (p.start_lba, p.sectors))
            .collect()
    }
    /// The same disk with a GPT listing both volumes.
    fn gpt_disk() -> Vec<u8> {
        let mut d = blank_disk();
        put(&mut d, 1, b"EFI PART"); // what is left of a wiped GPT
        let p = plan(&mem(&d), &[B * 512, A * 512]).unwrap();
        write(&mut d, &p);
        d
    }

    #[test]
    fn wiped_mbr_disk_gets_both_partitions_back() {
        let mut d = blank_disk();
        let f = find(&mem(&d), |_| {});
        assert_eq!(f.len(), 2, "{f:?}");
        assert!(f.iter().all(|v| v.restorable && !v.conflict));
        assert_eq!((f[0].offset, f[0].len), (A * 512, V * 512));
        let p = plan(&mem(&d), &[f[0].offset, f[1].offset]).unwrap();
        write(&mut d, &p);
        assert_eq!(starts(&d), [(A, V), (B, V)]);
        let f = find(&mem(&d), |_| {});
        assert!(f.iter().all(|v| v.status == Status::InTable));
        assert!(plan(&mem(&d), &[A * 512]).is_err());
    }

    #[test]
    fn broken_gpt_is_rebuilt_as_gpt() {
        let d = gpt_disk();
        assert_eq!(starts(&d), [(A, V), (B, V)]);
        assert!(crate::diagnose(&mem(&d)).is_empty(), "both copies valid");
    }

    #[test]
    fn partition_deleted_from_gpt_is_added_back_and_others_kept() {
        let mut d = blank_disk();
        put(&mut d, 1, b"EFI PART");
        let p = plan(&mem(&d), &[A * 512]).unwrap();
        write(&mut d, &p);
        let before = d[1024..1024 + 128].to_vec();
        let f = find(&mem(&d), |_| {});
        assert_eq!(f[0].status, Status::InTable);
        assert_eq!(f[1].status, Status::Lost);
        let p = plan(&mem(&d), &[B * 512]).unwrap();
        write(&mut d, &p);
        assert_eq!(starts(&d), [(A, V), (B, V)]);
        assert_eq!(d[1024..1024 + 128], before, "existing entry untouched");
        assert!(crate::diagnose(&mem(&d)).is_empty());
    }

    #[test]
    fn placeholder_from_initialising_the_disk_is_replaced() {
        let mut d = gpt_disk();
        // Rebuild the table so it only holds Windows' reserved partition.
        let mut arr = vec![0u8; 128 * 128];
        arr[0..16].copy_from_slice(&guid(MSR));
        arr[16] = 1;
        arr[32..40].copy_from_slice(&34u64.to_le_bytes());
        arr[40..48].copy_from_slice(&32767u64.to_le_bytes());
        let last = d.len() as u64 / 512 - 1;
        for lba in [1, last] {
            let c = gpt::read_copy(&mem(&d), lba).unwrap();
            put(&mut d, c.header.entries_lba, &arr);
            put(&mut d, lba, &header_for(&c.header, &arr));
        }
        let f = find(&mem(&d), |_| {});
        assert!(f.iter().all(|v| v.restorable), "{f:?}");
        let p = plan(&mem(&d), &[A * 512, B * 512]).unwrap();
        write(&mut d, &p);
        assert_eq!(starts(&d), [(A, V), (B, V)]);
    }

    #[test]
    fn space_in_use_is_never_overwritten() {
        let mut d = blank_disk();
        let p = plan(&mem(&d), &[A * 512]).unwrap();
        write(&mut d, &p);
        // Stretch the entry over the second volume.
        d[446 + 12..446 + 16].copy_from_slice(&((B + 100) as u32).to_le_bytes());
        let f = find(&mem(&d), |_| {});
        assert_eq!(f[1].status, Status::Covered);
        assert!(!f[1].restorable);
        assert!(plan(&mem(&d), &[B * 512]).is_err());
    }

    #[test]
    fn live_mbr_partitions_survive_a_leftover_gpt() {
        let mut d = gpt_disk(); // valid GPT copies stay behind
        d[446..510].fill(0);
        let a = find(&mem(&blank_disk()), |_| {}).remove(0);
        d[446..462].copy_from_slice(&mbr_entry(&a));
        let f = find(&mem(&d), |_| {});
        assert_eq!((f[0].status, f[1].status), (Status::InTable, Status::Lost));
        let p = plan(&mem(&d), &[B * 512]).unwrap();
        assert_eq!(p.writes.len(), 1);
        write(&mut d, &p);
        assert_eq!(starts(&d), [(A, V), (B, V)]);
    }

    #[test]
    fn overlapping_finds_are_flagged_and_not_both_restored() {
        let mut d = blank_disk();
        // An older volume whose start survives inside the first one.
        put(&mut d, A + 2048 * 10, &fat32(V)[..64 * 512]);
        let f = find(&mem(&d), |_| {});
        assert_eq!(f.len(), 3);
        assert!(f.iter().all(|v| v.conflict));
        assert!(plan(&mem(&d), &[A * 512, (A + 20480) * 512]).is_err());
    }

    #[test]
    fn leftover_boot_sector_without_a_volume_is_ignored() {
        let mut d = vec![0u8; 80 << 20];
        put(&mut d, A, &fat32(V)[..512]);
        assert!(find(&mem(&d), |_| {}).is_empty());
    }

    #[test]
    fn ext_with_an_impossible_record_size_is_refused() {
        let mut d = vec![0u8; 1 << 20];
        let s = 1024;
        d[s + 4..s + 8].copy_from_slice(&1024u32.to_le_bytes()); // blocks
        d[s + 20] = 1; // first block
        d[s + 56..s + 58].copy_from_slice(&0xEF53u16.to_le_bytes());
        d[s + 76] = 1; // record size is given
        d[2048 + 8] = 5; // file table of the first group
        let root = |size: usize| 5 * 1024 + size;
        for (size, good) in [(256u16, true), (511, false), (0, false), (0xFFFF, false)] {
            let mut d = d.clone();
            d[s + 88..s + 90].copy_from_slice(&size.to_le_bytes());
            d[root(size as usize) + 1] = 0x41;
            let v = ext(&mem(&d), 0, &d[..4096]);
            assert_eq!(v.is_some(), good, "record size {size}");
        }
    }
}
