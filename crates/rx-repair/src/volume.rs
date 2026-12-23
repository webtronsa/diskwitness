//! Is a volume safe to move or to change the partition of? Read-only.
//!
//! Only volumes whose own records say that they were closed properly pass:
//! NTFS, FAT, exFAT, ext2/3/4 and Linux swap. Anything encrypted, damaged,
//! not cleanly closed or not recognised is refused.

use crate::{boot, le16, le32, le64, lost};
use anyhow::{bail, Context, Result};
use rx_fs::ntfs::{decode_runs, Run};
use rx_media::{BlockSource, SECTOR};

#[derive(Debug, Clone)]
pub struct Volume {
    pub fs: &'static str,
    /// How much of its partition the volume needs.
    pub len: u64,
    pub label: String,
}

/// Is there nothing at all in the places where volumes keep their headers?
pub fn blank(src: &dyn BlockSource, at: u64, len: u64) -> Result<bool> {
    let n = len.min(1 << 20);
    let zero = |o| -> Result<bool> { Ok(src.read_full(o, n as usize)?.iter().all(|&b| b == 0)) };
    Ok(zero(at)? && zero(at + len - n)?)
}

/// Check the volume in the partition at `at`, `len` bytes long.
pub fn check(src: &dyn BlockSource, at: u64, len: u64) -> Result<Volume> {
    if len < 64 * SECTOR || at.checked_add(len).is_none_or(|e| e > src.size()) {
        bail!("the partition is too small or reaches past the end of the disk");
    }
    let b = src.read_full(at, 4096)?;
    const TO_GO: [u8; 16] = [
        0x3B, 0xD6, 0x67, 0x49, 0x29, 0x2E, 0xD8, 0x4A, 0x83, 0x99, 0xF6, 0xA3, 0x39, 0xE3, 0xD0,
        0x01,
    ];
    if b[3..11] == *b"-FVE-FS-" || b[424..440] == TO_GO {
        bail!("it is encrypted with BitLocker, which is not supported");
    }
    if b[..6] == *b"LUKS\xBA\xBE" {
        bail!("it is encrypted with LUKS, which is not supported");
    }
    if b[512..].chunks(512).any(|s| s.starts_with(b"LABELONE")) || b.starts_with(b"LABELONE") {
        bail!("it belongs to Linux LVM, which is not supported");
    }
    // Linux arrays keep a header near the end, outside the volume.
    for o in [
        (len & !0xFFFF).saturating_sub(0x1_0000),
        (len / SECTOR - 16) / 8 * 8 * SECTOR,
    ] {
        if len - o >= SECTOR && le32(&src.read_full(at + o, 512)?, 0) == 0xA92B_4EFC {
            bail!("it is part of a RAID array, which is not supported");
        }
    }
    if b[4086..4096] == *b"SWAPSPACE2" {
        let pages = le32(&b, 1028) as u64 + 1;
        if le32(&b, 1024) != 1 || pages * 4096 > len {
            bail!("its swap header is damaged");
        }
        return Ok(Volume {
            fs: "Linux swap",
            len: pages * 4096,
            label: String::new(),
        });
    }
    let Some(v) = lost::probe(src, at) else {
        bail!("it holds no intact volume that DiskWitness recognises. It may be damaged, encrypted, or of an unknown kind");
    };
    if v.len > len {
        bail!("its {} volume is bigger than the partition", v.fs);
    }
    match v.fs {
        "NTFS" => ntfs(src, at, &b)?,
        "exFAT" => exfat(src, at, &b)?,
        "FAT12" | "FAT16" | "FAT32" => fat(src, at, &b, v.fs)?,
        "ext2" | "ext3" | "ext4" => ext(&b[1024..2048])?,
        other => bail!("it holds {other}, which is not supported yet"),
    }
    Ok(Volume {
        fs: v.fs,
        len: v.len,
        label: v.label,
    })
}

const UNCLEAN: &str = "was not closed cleanly. Connect it to its computer, let the system check it, then shut down fully or eject it and try again";

fn ext(s: &[u8]) -> Result<()> {
    // With checksums, the header must match its own.
    if le32(s, 100) & 0x400 != 0 && le32(s, 1020) != !rx_media::vdisk::crc32c(&s[..1020], 0..0) {
        bail!("its ext4 header is damaged (checksum mismatch)");
    }
    let (state, incompat) = (le16(s, 58), le32(s, 96));
    if state & 2 != 0 {
        bail!("its volume has recorded errors; run a filesystem check first");
    }
    // Bit 2: the journal holds changes that were not finished.
    if state & 1 == 0 || state & 4 != 0 || incompat & 4 != 0 {
        bail!("its volume {UNCLEAN}");
    }
    if incompat & 0x100 != 0 {
        bail!("its volume may be in use by several computers, which is not supported");
    }
    Ok(())
}

fn exfat(src: &dyn BlockSource, at: u64, b: &[u8]) -> Result<()> {
    if b[108] != 9 {
        bail!("it does not use 512-byte sectors, which is not supported");
    }
    let flags = le16(b, 106);
    if flags & 4 != 0 {
        bail!("its volume has recorded disk errors; image the drive instead");
    }
    if flags & 2 != 0 {
        bail!("its volume {UNCLEAN}");
    }
    // The main copy was checked when the volume was recognised.
    if !boot::exfat_region_ok(&src.read_full(at + 12 * SECTOR, 12 * 512)?, 512) {
        bail!("the backup copy of its boot region is damaged");
    }
    Ok(())
}

fn fat(src: &dyn BlockSource, at: u64, b: &[u8], fs: &str) -> Result<()> {
    if le16(b, 11) != 512 {
        bail!("it does not use 512-byte sectors, which is not supported");
    }
    let wide = le16(b, 22) == 0;
    let size = if wide {
        le32(b, 36) as u64
    } else {
        le16(b, 22) as u64
    } * SECTOR;
    let first = at + le16(b, 14) as u64 * SECTOR;
    let head = src.read_full(first, 512)?;
    let (clean, sound, mounted) = match fs {
        "FAT32" => (
            le32(&head, 4) & 0x0800_0000 != 0,
            le32(&head, 4) & 0x0400_0000 != 0,
            b[65] & 1 != 0,
        ),
        "FAT16" => (
            le16(&head, 2) & 0x8000 != 0,
            le16(&head, 2) & 0x4000 != 0,
            b[37] & 1 != 0,
        ),
        _ => (true, true, b[37] & 1 != 0),
    };
    if !sound {
        bail!("its volume has recorded disk errors; image the drive instead");
    }
    if !clean || mounted {
        bail!("its volume {UNCLEAN}");
    }
    // Both copies of the table must agree, unless only one is in use.
    if b[16] >= 2 && !(wide && b[40] & 0x80 != 0) {
        let mut o = 0;
        while o < size {
            let n = (size - o).min(1 << 20) as usize;
            if src.read_full(first + o, n)? != src.read_full(first + size + o, n)? {
                bail!("the two copies of its file table differ; run a filesystem check first");
            }
            o += n as u64;
        }
    }
    Ok(())
}

// ------------------------------------------------------------ NTFS

/// Undo NTFS's protection against torn writes. False if one happened.
fn fixup(r: &mut [u8], magic: &[u8; 4]) -> bool {
    let (at, n) = (le16(r, 4) as usize, le16(r, 6) as usize);
    if r[..4] != *magic || n != r.len() / 512 + 1 || at + n * 2 > r.len() {
        return false;
    }
    for i in 1..n {
        let end = i * 512 - 2;
        if r[end..end + 2] != r[at..at + 2] {
            return false;
        }
        let k = at + i * 2;
        (r[end], r[end + 1]) = (r[k], r[k + 1]);
    }
    true
}

/// First attribute of this type in a file record.
fn attribute(r: &[u8], ty: u32) -> Option<&[u8]> {
    let mut o = le16(r, 20) as usize;
    while o + 24 <= r.len() && le32(r, o) != u32::MAX {
        let len = le32(r, o + 4) as usize;
        if len < 24 || o + len > r.len() {
            return None;
        }
        if le32(r, o) == ty {
            return Some(&r[o..o + len]);
        }
        o += len;
    }
    None
}

fn runs(a: &[u8]) -> Option<Vec<Run>> {
    // Stored outside the record, from its first piece on.
    if a[8] == 0 || a.len() < 64 || le64(a, 16) != 0 {
        return None;
    }
    Some(decode_runs(a.get(le16(a, 32) as usize..)?))
}

struct Ntfs<'a> {
    src: &'a dyn BlockSource,
    at: u64,
    cluster: u64,
    record: u64,
    mft: Vec<Run>,
}

impl Ntfs<'_> {
    /// `len` bytes at `pos` of a file; they may not cross into another run.
    fn read(&self, runs: &[Run], mut pos: u64, len: usize) -> Option<Vec<u8>> {
        for r in runs {
            let n = r.len.checked_mul(self.cluster)?;
            if pos < n {
                let o = r.lcn?.checked_mul(self.cluster)?.checked_add(pos)?;
                return self.src.read_full(self.at.checked_add(o)?, len).ok();
            }
            pos -= n;
        }
        None
    }

    fn file(&self, n: u64) -> Option<Vec<u8>> {
        let mut r = self.read(&self.mft, n.checked_mul(self.record)?, self.record as usize)?;
        fixup(&mut r, b"FILE").then_some(r)
    }
}

fn ntfs(src: &dyn BlockSource, at: u64, b: &[u8]) -> Result<()> {
    if le16(b, 11) != 512 {
        bail!("it does not use 512-byte sectors, which is not supported");
    }
    let cluster = b[13] as u64 * SECTOR;
    let record = match b[64] as i8 {
        n if n > 0 => n as u64 * cluster,
        n => 1u64.checked_shl(-(n as i32) as u32).unwrap_or(0),
    };
    if !matches!(record, 1024 | 2048 | 4096) {
        bail!("its NTFS header is damaged");
    }
    let damaged = "its NTFS file table is damaged";
    let place = |o: usize| le64(b, o).checked_mul(cluster)?.checked_add(at);
    let (mft, mirror) = (place(48).context(damaged)?, place(56).context(damaged)?);
    let mut v = Ntfs {
        src,
        at,
        cluster,
        record,
        mft: Vec::new(),
    };
    let mut first = src.read_full(mft, record as usize)?;
    if !fixup(&mut first, b"FILE") {
        bail!(damaged);
    }
    v.mft = attribute(&first, 0x80).and_then(runs).context(damaged)?;
    // NTFS keeps a second copy of its four most important records.
    for i in 0..4 {
        let mut copy = src
            .read_full(
                mirror.checked_add(i * record).context(damaged)?,
                record as usize,
            )
            .context(damaged)?;
        let ok = fixup(&mut copy, b"FILE");
        let used = (le32(&copy, 24) as usize).min(copy.len());
        let start = (le16(&copy, 4) as usize + le16(&copy, 6) as usize * 2).min(used);
        if !ok || v.file(i).context(damaged)?[start..used] != copy[start..used] {
            bail!("{damaged} (its two copies differ)");
        }
    }

    let info = v.file(3).context(damaged)?;
    let info = attribute(&info, 0x70).context(damaged)?;
    let value = le16(info, 20) as usize;
    let flags = info.get(value + 10..value + 12).context(damaged)?;
    // Dirty, or a resize, upgrade or repair was under way.
    if le16(flags, 0) & 0x4037 != 0 {
        bail!("its volume {UNCLEAN}");
    }

    let log = v.file(2).context(damaged)?;
    let log = attribute(&log, 0x80).and_then(runs).context(damaged)?;
    if !log_clean(&v, &log).context(damaged)? {
        bail!("its volume {UNCLEAN}");
    }
    if hibernated(&v).context(damaged)? {
        bail!("Windows is hibernated on it (Fast Startup does this too). Start Windows, choose Restart or shut down with Shift held, then try again");
    }
    Ok(())
}

/// Are there no unfinished changes in the log? None if it cannot be read.
fn log_clean(v: &Ntfs, log: &[Run]) -> Option<bool> {
    let head = v.read(log, 0, 512)?;
    if head.iter().all(|&b| b == 0xFF) {
        return Some(true); // never used, or emptied
    }
    let mut newest: Option<(u64, bool)> = None;
    let mut size = le32(&head, 16) as u64;
    if !matches!(size, 4096 | 8192 | 16384 | 32768 | 65536) {
        size = 4096;
    }
    for i in 0..2 {
        let mut p = v.read(log, i * size, size as usize)?;
        if !fixup(&mut p, b"RSTR") {
            continue;
        }
        let area = le16(&p, 24) as usize;
        let Some(a) = p.get(area..area + 16) else {
            continue;
        };
        let clean = le16(a, 12) == 0xFFFF || le16(a, 14) & 2 != 0;
        if newest.is_none_or(|n| le64(a, 0) > n.0) {
            newest = Some((le64(a, 0), clean));
        }
    }
    Some(newest?.1)
}

/// Does hiberfil.sys hold a sleeping Windows? None if that cannot be told.
fn hibernated(v: &Ntfs) -> Option<bool> {
    let root = v.file(5)?;
    // Names are compared in lower case; the entry starts 0x52 bytes before.
    let name: Vec<u8> = "hiberfil.sys"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let find = |b: &[u8]| {
        let p = b
            .windows(name.len())
            .position(|w| w.eq_ignore_ascii_case(&name))?;
        Some(le64(b, p.checked_sub(0x52)?) & 0xFFFF_FFFF_FFFF)
    };
    let mut file = find(&root);
    if let Some(a) = attribute(&root, 0xA0) {
        // Folder blocks are 4 KiB on every volume Windows starts from.
        let list = runs(a)?;
        let total = le64(a, 48).min(64 << 20);
        for i in 0..total / 4096 {
            if file.is_some() {
                break;
            }
            // Unused blocks hold nothing.
            let mut b = v.read(&list, i * 4096, 4096)?;
            if fixup(&mut b, b"INDX") {
                file = find(&b);
            }
        }
    } else if attribute(&root, 0x20).is_some() {
        return None;
    }
    let Some(n) = file else { return Some(false) };
    let r = v.file(n)?;
    let data = attribute(&r, 0x80)?;
    if data[8] == 0 {
        return Some(false); // too small to hold one
    }
    let head = v.read(&runs(data)?, 0, 512)?;
    Some(head[..4].eq_ignore_ascii_case(b"hibr"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rx_media::MemSource;

    /// Put an empty swap area of `len` bytes at `at`.
    pub fn swap(d: &mut [u8], at: usize, len: usize) {
        d[at + 1024] = 1;
        d[at + 1028..at + 1032].copy_from_slice(&(len as u32 / 4096 - 1).to_le_bytes());
        d[at + 4086..at + 4096].copy_from_slice(b"SWAPSPACE2");
    }

    #[test]
    fn refuses_what_it_cannot_vouch_for() {
        let check = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut d = vec![0u8; 70_000 * 512];
            f(&mut d);
            let len = d.len() as u64;
            let src = MemSource {
                name: "v".into(),
                data: d,
            };
            super::check(&src, 0, len)
                .map(|v| (v.fs, v.len))
                .map_err(|e| e.to_string())
        };
        assert_eq!(check(&|d| swap(d, 0, 8192)), Ok(("Linux swap", 8192)));
        assert!(check(&|_| {}).unwrap_err().contains("no intact volume"));
        assert!(check(&|d| d[..6].copy_from_slice(b"LUKS\xBA\xBE"))
            .unwrap_err()
            .contains("LUKS"));
        assert!(check(&|d| d[3..11].copy_from_slice(b"-FVE-FS-"))
            .unwrap_err()
            .contains("BitLocker"));
        let fat = |d: &mut Vec<u8>| {
            *d = boot::tests::fat32(70_000);
            let (a, b) = (32 * 512, 632 * 512);
            d.copy_within(a..a + 512, b);
        };
        assert_eq!(check(&fat), Ok(("FAT32", 70_000 * 512)));
        assert!(check(&|d| {
            fat(d);
            d[65] = 1;
        })
        .unwrap_err()
        .contains("not closed cleanly"));
        assert!(check(&|d| {
            fat(d);
            d[40 * 512] = 1;
        })
        .unwrap_err()
        .contains("copies"));
    }
}
