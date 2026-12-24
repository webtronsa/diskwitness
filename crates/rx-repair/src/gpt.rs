//! GPT repairs. A GPT disk keeps two copies of its partition table: the
//! primary (LBA 1 and the entry array after it) and the backup (the last LBA
//! and the entry array before it). When one copy is damaged the other is
//! complete, so it can be rebuilt exactly.

use crate::{le32, le64, Plan, Severity, Write};
use rx_media::{BlockSource, SECTOR};

#[derive(Clone)]
pub(crate) struct Header {
    pub raw: Vec<u8>,
    pub my_lba: u64,
    pub alt_lba: u64,
    pub last_usable: u64,
    pub entries_lba: u64,
    pub n_entries: u32,
    pub entry_size: u32,
    pub entries_crc: u32,
}

impl Header {
    fn size(&self) -> usize {
        le32(&self.raw, 12) as usize
    }
    /// A header for a new table; locations are filled in by [`build`].
    pub fn template(raw: Vec<u8>) -> Self {
        Self {
            my_lba: 0,
            alt_lba: 0,
            last_usable: le64(&raw, 48),
            entries_lba: 0,
            n_entries: le32(&raw, 80),
            entry_size: le32(&raw, 84),
            entries_crc: le32(&raw, 88),
            raw,
        }
    }
    pub fn array_bytes(&self) -> usize {
        self.n_entries as usize * self.entry_size as usize
    }
    fn array_sectors(&self) -> u64 {
        (self.array_bytes() as u64).div_ceil(SECTOR)
    }
}

pub(crate) fn parse(b: &[u8]) -> Option<Header> {
    if b.len() < 512 || b[0..8] != *b"EFI PART" {
        return None;
    }
    let hsize = le32(b, 12) as usize;
    if !(92..=512).contains(&hsize) {
        return None;
    }
    let mut h = b[..hsize].to_vec();
    h[16..20].fill(0);
    if crc32fast::hash(&h) != le32(b, 16) {
        return None;
    }
    let entry_size = le32(b, 84);
    let n_entries = le32(b, 80);
    if !(128..=4096).contains(&entry_size) || n_entries == 0 || n_entries > 16384 {
        return None;
    }
    Some(Header {
        raw: b[..512].to_vec(),
        my_lba: le64(b, 24),
        alt_lba: le64(b, 32),
        last_usable: le64(b, 48),
        entries_lba: le64(b, 72),
        n_entries,
        entry_size,
        entries_crc: le32(b, 88),
    })
}

/// Build a header sector from a template with new locations, CRC recomputed.
pub(crate) fn build(t: &Header, my: u64, alt: u64, entries_lba: u64) -> Vec<u8> {
    let mut b = t.raw.clone();
    b[24..32].copy_from_slice(&my.to_le_bytes());
    b[32..40].copy_from_slice(&alt.to_le_bytes());
    b[72..80].copy_from_slice(&entries_lba.to_le_bytes());
    b[16..20].fill(0);
    let crc = crc32fast::hash(&b[..t.size()]);
    b[16..20].copy_from_slice(&crc.to_le_bytes());
    b
}

pub(crate) struct Copy {
    pub header: Header,
    /// Entry array padded to whole sectors.
    pub array: Vec<u8>,
    pub array_ok: bool,
}

pub(crate) fn read_copy(src: &dyn BlockSource, lba: u64) -> Option<Copy> {
    let header = parse(&src.read_full(lba * SECTOR, 512).ok()?)?;
    if header.my_lba != lba {
        return None;
    }
    let array = src
        .read_full(
            header.entries_lba.checked_mul(SECTOR)?,
            (header.array_sectors() * SECTOR) as usize,
        )
        .ok()?;
    let array_ok = crc32fast::hash(&array[..header.array_bytes()]) == header.entries_crc;
    Some(Copy {
        header,
        array,
        array_ok,
    })
}

fn read(src: &dyn BlockSource, off: u64, len: usize) -> Vec<u8> {
    src.read_vec(off, len).unwrap_or_else(|_| vec![0; len])
}

/// Does this disk run on a plain MBR table? Then any GPT on it is a leftover
/// from before it was converted, and restoring that would hide live partitions.
pub(crate) fn mbr_in_use(mbr: &[u8]) -> bool {
    let types = || mbr[446..510].as_chunks::<16>().0.iter().map(|e| e[4]);
    mbr[510..512] == [0x55, 0xAA] && types().any(|t| t != 0) && types().all(|t| t != 0xEE)
}

/// Sector 0 for a GPT disk, keeping the boot code already there.
pub(crate) fn protective_mbr(mbr: &[u8], last: u64) -> Vec<u8> {
    let mut new = mbr.to_vec();
    new[446..510].fill(0);
    let e = &mut new[446..462];
    e[1..4].copy_from_slice(&[0x00, 0x02, 0x00]);
    e[4] = 0xEE;
    e[5..8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    e[8..12].copy_from_slice(&1u32.to_le_bytes());
    e[12..16].copy_from_slice(&(last.min(0xFFFF_FFFF) as u32).to_le_bytes());
    new[510] = 0x55;
    new[511] = 0xAA;
    new
}

pub fn diagnose(src: &dyn BlockSource) -> Vec<Plan> {
    let mut plans = Vec::new();
    let sectors = src.size() / SECTOR;
    if sectors < 68 {
        return plans;
    }
    let mbr = read(src, 0, 512);
    if mbr_in_use(&mbr) {
        return plans;
    }
    let last = sectors - 1;
    let primary = read_copy(src, 1);
    // The backup normally sits on the last LBA. After a disk was cloned to a
    // bigger one it sits where the old disk ended: the primary says where.
    let backup = read_copy(src, last).or_else(|| {
        primary
            .as_ref()
            .filter(|p| p.header.alt_lba != last && p.header.alt_lba < last)
            .and_then(|p| read_copy(src, p.header.alt_lba))
    });
    let p_good = primary.as_ref().is_some_and(|c| c.array_ok);
    let b_good = backup.as_ref().is_some_and(|c| c.array_ok);

    // ---- primary from backup
    if !p_good && b_good {
        let b = backup.as_ref().unwrap();
        let h = &b.header;
        let first_usable = le64(&h.raw, 40);
        if 2 + h.array_sectors() <= first_usable {
            let new_hdr = build(h, 1, h.my_lba, 2);
            let damaged = if primary.is_some() {
                "The primary GPT partition list is damaged (checksum mismatch)"
            } else {
                "The primary GPT partition table at the start of the disk is missing or damaged"
            };
            plans.push(Plan {
                id: "gpt-primary".into(),
                title: "Restore the primary GPT from its backup".into(),
                problem: format!("{damaged}, so Windows and macOS may show the disk as empty or uninitialised."),
                fix: format!(
                    "Rebuild it from the intact backup copy at the end of the disk ({} partition slot(s)). Partitions and files are not touched.",
                    h.n_entries
                ),
                severity: Severity::Critical,
                writes: vec![
                    Write::new(SECTOR, "primary GPT header (LBA 1)", read(src, SECTOR, 512), new_hdr),
                    Write::new(
                        2 * SECTOR,
                        format!("primary GPT partition list (LBA 2–{})", 1 + h.array_sectors()),
                        read(src, 2 * SECTOR, b.array.len()),
                        b.array.clone(),
                    ),
                ],
            });
        }
    }

    // ---- backup from primary
    if p_good && (!b_good || backup.as_ref().is_some_and(|b| b.header.my_lba != last)) {
        let p = primary.as_ref().unwrap();
        let h = &p.header;
        let arr_lba = last - h.array_sectors();
        if arr_lba > h.last_usable {
            let moved = backup.as_ref().is_some_and(|b| b.header.my_lba != last)
                || (backup.is_none() && h.alt_lba != last);
            let mut writes = vec![
                Write::new(
                    arr_lba * SECTOR,
                    format!("backup GPT partition list (LBA {arr_lba}–{})", last - 1),
                    read(src, arr_lba * SECTOR, p.array.len()),
                    p.array.clone(),
                ),
                Write::new(
                    last * SECTOR,
                    format!("backup GPT header (LBA {last})"),
                    read(src, last * SECTOR, 512),
                    build(h, last, 1, arr_lba),
                ),
            ];
            if h.alt_lba != last {
                writes.push(Write::new(
                    SECTOR,
                    "primary GPT header (LBA 1): point to the new backup location",
                    p.header.raw.clone(),
                    build(h, 1, last, h.entries_lba),
                ));
            }
            plans.push(Plan {
                id: "gpt-backup".into(),
                title: "Rebuild the backup GPT".into(),
                problem: if moved {
                    "The backup GPT is not at the end of the disk, which usually means the disk was cloned to a bigger one. If the primary table is ever damaged there is nothing to restore it from.".into()
                } else {
                    "The backup GPT at the end of the disk is missing or damaged. The disk works, but if the primary table is ever damaged there is nothing to restore it from.".into()
                },
                fix: "Write a fresh backup copy from the intact primary table. Partitions and files are not touched.".into(),
                severity: Severity::Advisory,
                writes,
            });
        }
    }

    // ---- protective MBR
    if (p_good || b_good) && !(mbr[510] == 0x55 && mbr[511] == 0xAA) {
        let new = protective_mbr(&mbr, last);
        plans.push(Plan {
            id: "mbr-protective".into(),
            title: "Restore the protective MBR".into(),
            problem: "Sector 0 has no valid MBR. On a GPT disk this sector protects the partitions; without it some systems treat the disk as blank and offer to initialise it.".into(),
            fix: "Write a standard protective MBR covering the disk. Boot code bytes in the sector are kept.".into(),
            severity: Severity::Critical,
            writes: vec![Write::new(0, "MBR (LBA 0)", mbr, new)],
        });
    }
    plans
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rx_media::MemSource;

    /// A 4 MiB GPT disk with one partition, both copies valid.
    pub fn disk() -> Vec<u8> {
        let sectors = 8192u64;
        let last = sectors - 1;
        let mut d = vec![0u8; (sectors * SECTOR) as usize];
        // protective MBR
        d[446 + 1..446 + 4].copy_from_slice(&[0, 2, 0]);
        d[446 + 4] = 0xEE;
        d[446 + 5..446 + 8].copy_from_slice(&[0xFF; 3]);
        d[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
        d[446 + 12..446 + 16].copy_from_slice(&(last as u32).to_le_bytes());
        d[510] = 0x55;
        d[511] = 0xAA;
        // one entry: basic data, LBA 2048..4095
        let mut arr = vec![0u8; 128 * 128];
        arr[0..16].copy_from_slice(&[
            0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26,
            0x99, 0xC7,
        ]);
        arr[16] = 1;
        arr[32..40].copy_from_slice(&2048u64.to_le_bytes());
        arr[40..48].copy_from_slice(&4095u64.to_le_bytes());
        let mut h = vec![0u8; 512];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&(last - 33).to_le_bytes());
        h[56..72].copy_from_slice(&[7u8; 16]);
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&crc32fast::hash(&arr).to_le_bytes());
        let t = Header {
            raw: h,
            my_lba: 0,
            alt_lba: 0,
            last_usable: 0,
            entries_lba: 0,
            n_entries: 128,
            entry_size: 128,
            entries_crc: 0,
        };
        let s = SECTOR as usize;
        d[s..2 * s].copy_from_slice(&build(&t, 1, last, 2));
        d[2 * s..2 * s + arr.len()].copy_from_slice(&arr);
        let b_arr = (last - 32) as usize * s;
        d[b_arr..b_arr + arr.len()].copy_from_slice(&arr);
        d[last as usize * s..].copy_from_slice(&build(&t, last, 1, last - 32));
        d
    }

    fn apply_mem(d: &mut [u8], p: &Plan) {
        for w in &p.writes {
            let o = w.offset as usize;
            assert_eq!(&d[o..o + w.len], &w.old[..]);
            d[o..o + w.len].copy_from_slice(&w.new);
        }
    }

    #[test]
    fn healthy_disk_needs_nothing() {
        let src = MemSource {
            name: "d".into(),
            data: disk(),
        };
        assert!(crate::diagnose(&src).is_empty());
    }

    #[test]
    fn primary_restored_byte_exact() {
        let good = disk();
        let mut d = good.clone();
        d[512..1024].fill(0); // wipe primary header
        d[1024..1100].fill(0xAA); // and part of the array
        let plans = crate::diagnose(&MemSource {
            name: "d".into(),
            data: d.clone(),
        });
        let p = plans.iter().find(|p| p.id == "gpt-primary").expect("plan");
        apply_mem(&mut d, p);
        assert_eq!(d, good);
    }

    #[test]
    fn backup_restored_byte_exact() {
        let good = disk();
        let mut d = good.clone();
        let n = d.len();
        d[n - 512..].fill(0);
        let plans = crate::diagnose(&MemSource {
            name: "d".into(),
            data: d.clone(),
        });
        let p = plans.iter().find(|p| p.id == "gpt-backup").expect("plan");
        assert_eq!(p.severity, Severity::Advisory);
        apply_mem(&mut d, p);
        assert_eq!(d, good);
    }

    #[test]
    fn leftover_gpt_on_an_mbr_disk_is_not_restored() {
        let mut d = disk();
        d[512..1024].fill(0);
        d[446 + 4] = 0x07; // converted: sector 0 now lists a real partition
        assert!(crate::gpt::diagnose(&MemSource {
            name: "d".into(),
            data: d
        })
        .is_empty());
    }

    #[test]
    fn protective_mbr_restored() {
        let good = disk();
        let mut d = good.clone();
        d[0..512].fill(0);
        let plans = crate::diagnose(&MemSource {
            name: "d".into(),
            data: d.clone(),
        });
        let p = plans
            .iter()
            .find(|p| p.id == "mbr-protective")
            .expect("plan");
        apply_mem(&mut d, p);
        assert_eq!(&d[446..462], &good[446..462]);
        assert_eq!(d[510..512], [0x55, 0xAA]);
    }
}
