//! Partition table parsing: MBR, extended (EBR chain) and GPT with its
//! backup header. All parsing is bounds-checked; damaged tables produce
//! warnings, never panics.

mod lvm;

use rx_media::{BlockSource, SECTOR};
use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub enum Scheme {
    Mbr,
    Gpt,
    /// A logical volume inside a partition.
    Lvm,
}

#[derive(Debug, Clone, Serialize)]
pub struct Partition {
    pub index: usize,
    pub scheme: Scheme,
    pub start_lba: u64,
    pub sectors: u64,
    /// MBR type byte as hex, or GPT type GUID.
    pub type_id: String,
    pub type_name: &'static str,
    pub name: String,
    pub bootable: bool,
}

impl Partition {
    pub fn offset(&self) -> u64 {
        self.start_lba.saturating_mul(SECTOR)
    }
    pub fn len(&self) -> u64 {
        self.sectors.saturating_mul(SECTOR)
    }
    pub fn is_empty(&self) -> bool {
        self.sectors == 0
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Table {
    pub partitions: Vec<Partition>,
    pub warnings: Vec<String>,
    pub gpt_primary_ok: Option<bool>,
    pub gpt_backup_ok: Option<bool>,
}

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

pub fn mbr_type_name(t: u8) -> &'static str {
    match t {
        0x01 => "FAT12",
        0x04 | 0x06 | 0x0E => "FAT16",
        0x05 | 0x0F | 0x85 => "Extended",
        0x07 => "NTFS / exFAT",
        0x0B | 0x0C => "FAT32",
        0x27 => "Windows Recovery",
        0x82 => "Linux swap",
        0x83 => "Linux",
        0x8E => "Linux LVM",
        0xA5 => "FreeBSD",
        0xAF => "HFS / HFS+",
        0xEE => "GPT protective",
        0xEF => "EFI System",
        0xFD => "Linux RAID",
        _ => "Unknown",
    }
}

/// Format a GPT GUID (mixed-endian) as text.
pub fn guid_str(g: &[u8]) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        le32(g, 0),
        le16(g, 4),
        le16(g, 6),
        g[8],
        g[9],
        g[10],
        g[11],
        g[12],
        g[13],
        g[14],
        g[15]
    )
}

pub fn gpt_type_name(guid: &str) -> &'static str {
    match guid {
        "C12A7328-F81F-11D2-BA4B-00A0C93EC93B" => "EFI System",
        "E3C9E316-0B5C-4DB8-817D-F92DF00215AE" => "Microsoft Reserved",
        "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7" => "Microsoft Basic Data",
        "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC" => "Windows Recovery",
        "5808C8AA-7E8F-42E0-85D2-E1E90434CFB3" => "LDM metadata",
        "E6D6D379-F507-44C2-A23C-238F2A3DF928" => "Linux LVM",
        "0FC63DAF-8483-4772-8E79-3D69D8477DE4" => "Linux filesystem",
        "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F" => "Linux swap",
        "48465300-0000-11AA-AA11-00306543ECAC" => "Apple HFS+",
        "7C3457EF-0000-11AA-AA11-00306543ECAC" => "Apple APFS",
        _ => "Unknown",
    }
}

/// The partition table, and the logical volumes inside Linux LVM partitions.
pub fn volumes(src: &dyn BlockSource) -> anyhow::Result<Table> {
    let mut t = read_table(src)?;
    let mut places: Vec<u64> = t.partitions.iter().map(Partition::offset).collect();
    if places.is_empty() {
        places.push(0);
    }
    for at in places {
        lvm::add(src, at, &mut t);
    }
    Ok(t)
}

pub fn read_table(src: &dyn BlockSource) -> anyhow::Result<Table> {
    let mut t = Table::default();
    let mbr = src.read_vec(0, 512)?;
    if mbr.len() < 512 || mbr[510] != 0x55 || mbr[511] != 0xAA {
        t.warnings.push("no MBR signature (0x55AA) at LBA 0".into());
        // Still try GPT: a damaged protective MBR doesn't kill the GPT.
        try_gpt(src, &mut t)?;
        return Ok(t);
    }
    let entries: Vec<(u8, u8, u32, u32)> = (0..4)
        .map(|i| {
            let o = 446 + i * 16;
            (mbr[o], mbr[o + 4], le32(&mbr, o + 8), le32(&mbr, o + 12))
        })
        .collect();

    if entries.iter().any(|e| e.1 == 0xEE) {
        try_gpt(src, &mut t)?;
        if !t.partitions.is_empty() {
            return Ok(t);
        }
        t.warnings
            .push("protective MBR present but no valid GPT found".into());
    }

    let disk_sectors = src.size() / SECTOR;
    for (i, &(flag, ty, lba, n)) in entries.iter().enumerate() {
        if ty == 0 || n == 0 {
            continue;
        }
        if lba as u64 + n as u64 > disk_sectors {
            t.warnings
                .push(format!("MBR entry {} extends past end of disk", i + 1));
        }
        if matches!(ty, 0x05 | 0x0F | 0x85) {
            walk_ebr(src, lba as u64, &mut t);
            continue;
        }
        t.partitions.push(Partition {
            index: t.partitions.len() + 1,
            scheme: Scheme::Mbr,
            start_lba: lba as u64,
            sectors: n as u64,
            type_id: format!("0x{ty:02X}"),
            type_name: mbr_type_name(ty),
            name: String::new(),
            bootable: flag == 0x80,
        });
    }
    Ok(t)
}

fn walk_ebr(src: &dyn BlockSource, ext_base: u64, t: &mut Table) {
    let mut ebr_lba = ext_base;
    // Bound the chain to stop loops in corrupted tables.
    for _ in 0..256 {
        let Ok(b) = src.read_vec(ebr_lba * SECTOR, 512) else {
            break;
        };
        if b.len() < 512 || b[510] != 0x55 || b[511] != 0xAA {
            t.warnings
                .push(format!("broken EBR chain at LBA {ebr_lba}"));
            return;
        }
        let (ty, rel, n) = (b[446 + 4], le32(&b, 446 + 8), le32(&b, 446 + 12));
        if ty != 0 && n != 0 {
            t.partitions.push(Partition {
                index: t.partitions.len() + 1,
                scheme: Scheme::Mbr,
                start_lba: ebr_lba + rel as u64,
                sectors: n as u64,
                type_id: format!("0x{ty:02X}"),
                type_name: mbr_type_name(ty),
                name: String::new(),
                bootable: false,
            });
        }
        let next = le32(&b, 462 + 8);
        if b[462 + 4] == 0 || next == 0 {
            return;
        }
        ebr_lba = ext_base + next as u64;
    }
    t.warnings
        .push("EBR chain too long; stopped (possible loop)".into());
}

struct GptHeader {
    entries_lba: u64,
    n_entries: u32,
    entry_size: u32,
    entries_crc: u32,
}

fn parse_gpt_header(b: &[u8]) -> Option<GptHeader> {
    if b.len() < 92 || b[0..8] != *b"EFI PART" {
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
    if !(128..=4096).contains(&entry_size) {
        return None;
    }
    Some(GptHeader {
        entries_lba: le64(b, 72),
        n_entries: le32(b, 80).min(1024),
        entry_size,
        entries_crc: le32(b, 88),
    })
}

fn try_gpt(src: &dyn BlockSource, t: &mut Table) -> anyhow::Result<()> {
    let last_lba = (src.size() / SECTOR).saturating_sub(1);
    let primary = parse_gpt_header(&src.read_vec(SECTOR, 512)?);
    let backup = if last_lba > 1 {
        parse_gpt_header(&src.read_vec(last_lba * SECTOR, 512)?)
    } else {
        None
    };
    t.gpt_primary_ok = Some(primary.is_some());
    t.gpt_backup_ok = Some(backup.is_some());
    if primary.is_none() && backup.is_some() {
        t.warnings
            .push("primary GPT header damaged; using backup header".into());
    }
    let Some(h) = primary.or(backup) else {
        return Ok(());
    };

    let bytes = src.read_vec(
        h.entries_lba.saturating_mul(SECTOR),
        (h.n_entries * h.entry_size) as usize,
    )?;
    if crc32fast::hash(&bytes) != h.entries_crc {
        t.warnings
            .push("GPT partition entry array CRC mismatch".into());
    }
    for (i, e) in bytes.chunks_exact(h.entry_size as usize).enumerate() {
        if e[..16].iter().all(|&x| x == 0) {
            continue;
        }
        let first = le64(e, 32);
        let last = le64(e, 40);
        if last < first {
            t.warnings
                .push(format!("GPT entry {} has end before start", i + 1));
            continue;
        }
        let name_u16: Vec<u16> = e[56..128]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|&c| c != 0)
            .collect();
        let type_id = guid_str(&e[0..16]);
        t.partitions.push(Partition {
            index: i + 1,
            scheme: Scheme::Gpt,
            start_lba: first,
            sectors: (last - first).saturating_add(1),
            type_name: gpt_type_name(&type_id),
            type_id,
            name: String::from_utf16_lossy(&name_u16),
            bootable: le64(e, 48) & 0x4 != 0,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::MemSource;

    #[test]
    fn parses_simple_mbr() {
        let mut d = vec![0u8; 512 * 4096];
        d[510] = 0x55;
        d[511] = 0xAA;
        let e = 446;
        d[e] = 0x80;
        d[e + 4] = 0x07;
        d[e + 8..e + 12].copy_from_slice(&2048u32.to_le_bytes());
        d[e + 12..e + 16].copy_from_slice(&1000u32.to_le_bytes());
        let t = read_table(&MemSource {
            name: "t".into(),
            data: d,
        })
        .unwrap();
        assert_eq!(t.partitions.len(), 1);
        assert_eq!(t.partitions[0].start_lba, 2048);
        assert!(t.partitions[0].bootable);
        assert_eq!(t.partitions[0].type_name, "NTFS / exFAT");
    }

    #[test]
    fn impossible_gpt_places_do_not_panic() {
        let mut d = vec![0u8; 512 * 8];
        for (i, (first, last)) in [(0, u64::MAX), (1 << 60, u64::MAX)].iter().enumerate() {
            let e = &mut d[1024 + i * 128..][..128];
            e[0] = 1;
            e[32..40].copy_from_slice(&u64::to_le_bytes(*first));
            e[40..48].copy_from_slice(&u64::to_le_bytes(*last));
        }
        let h = &mut d[512..604];
        h[..8].copy_from_slice(b"EFI PART");
        h[12] = 92;
        h[72] = 2; // the entries
        (h[80], h[84]) = (2, 128);
        let sum = crc32fast::hash(h);
        h[16..20].copy_from_slice(&sum.to_le_bytes());
        let t = read_table(&MemSource {
            name: "t".into(),
            data: d,
        })
        .unwrap();
        assert_eq!(t.partitions.len(), 2);
        assert_eq!(t.partitions[1].offset(), u64::MAX);
        assert_eq!(t.partitions[0].len(), u64::MAX);
    }

    #[test]
    fn garbage_does_not_panic() {
        let mut d: Vec<u8> = (0..512 * 64).map(|i| (i * 7 % 256) as u8).collect();
        d[510] = 0x55;
        d[511] = 0xAA;
        d[446 + 4] = 0xEE;
        let _ = read_table(&MemSource {
            name: "g".into(),
            data: d,
        })
        .unwrap();
    }
}
