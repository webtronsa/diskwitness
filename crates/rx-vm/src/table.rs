//! What a volume holds, and a new partition table to put before it.

use crate::format::{guid, new_id, put, MIB};
use rx_fs::bootsector::{self, FsKind};
use rx_media::BlockSource;

/// How a volume is entered in a partition table.
#[derive(Debug, Clone, PartialEq)]
pub struct Kind {
    pub name: &'static str,
    pub mbr: u8,
    pub gpt: &'static str,
    /// The sector size it was made for.
    pub sector: u32,
}

const BASIC: &str = "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7";
const LINUX: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";

/// `locked`: the name of the encryption, if the volume is copied encrypted.
pub fn identify(vol: &dyn BlockSource, locked: Option<&'static str>) -> Option<Kind> {
    let of = |name, mbr, gpt, sector| {
        Some(Kind {
            name,
            mbr,
            gpt,
            sector: if sector == 4096 { 4096 } else { 512 },
        })
    };
    let boot = vol.read_vec(0, 512).unwrap_or_default();
    match locked {
        Some("BitLocker") => {
            let sector = boot
                .get(11..13)
                .map_or(512, |b| b[0] as u32 | (b[1] as u32) << 8);
            return of("BitLocker", 7, BASIC, sector);
        }
        Some(name) => return of(name, 0x83, LINUX, 512),
        None => {}
    }
    if let Some(b) = bootsector::identify(&boot) {
        let (name, mbr) = match b.kind {
            FsKind::Ntfs => ("NTFS", 7),
            FsKind::ExFat => ("exFAT", 7),
            FsKind::Fat32 => ("FAT32", 0x0C),
            FsKind::Fat16 => ("FAT16", 0x0E),
            FsKind::Fat12 => ("FAT12", 1),
        };
        return of(name, mbr, BASIC, b.bytes_per_sector);
    }
    const HFS: &str = "48465300-0000-11AA-AA11-00306543ECAC";
    const APFS: &str = "7C3457EF-0000-11AA-AA11-00306543ECAC";
    const LVM: &str = "E6D6D379-F507-44C2-A23C-238F2A3DF928";
    if rx_fs::refs::detect(vol) {
        of("ReFS", 7, BASIC, 512)
    } else if rx_fs::ext4::detect(vol) {
        of("ext", 0x83, LINUX, 512)
    } else if rx_fs::xfs::detect(vol) {
        of("XFS", 0x83, LINUX, 512)
    } else if rx_fs::btrfs::detect(vol) {
        of("Btrfs", 0x83, LINUX, 512)
    } else if rx_fs::hfsplus::detect(vol) {
        of("HFS+", 0xAF, HFS, 512)
    } else if rx_fs::apfs::detect(vol) {
        of("APFS", 0xAF, APFS, 512)
    } else if (0..4).any(|i| vol.read_vec(i * 512, 8).is_ok_and(|b| b == b"LABELONE")) {
        of("Linux LVM", 0x8E, LVM, 512)
    } else {
        None
    }
}

/// For a volume that is not recognised.
pub fn unknown() -> Kind {
    Kind {
        name: "unknown",
        mbr: 7,
        gpt: BASIC,
        sector: 512,
    }
}

/// A partition table for one partition that starts at 1 MiB.
pub struct Wrap {
    pub gpt: bool,
    /// The first MiB of the disk.
    pub head: Vec<u8>,
    /// The end of the disk: from here on, and these bytes.
    pub tail: (u64, Vec<u8>),
    pub size: u64,
}

/// MBR works everywhere and needs nothing at the end of the disk, but ends at
/// 2 TiB; larger volumes and those with 4096-byte sectors get a GPT.
pub fn wrap(kind: &Kind, len: u64) -> Wrap {
    let sector = kind.sector as u64;
    let body = len.next_multiple_of(sector);
    let mut head = vec![0; MIB as usize];
    let first = MIB / sector;
    let size = (MIB + body).next_multiple_of(MIB);
    if sector == 512 && size / 512 <= u32::MAX as u64 {
        protective(&mut head, kind.mbr, first, body / 512);
        put(&mut head, 440, &new_id()[..4]);
        return Wrap {
            gpt: false,
            head,
            tail: (size, vec![]),
            size,
        };
    }

    const LIST: u64 = 128 * 128;
    let list = LIST / sector;
    // The spare copy of the table lies after the partition.
    let size = (MIB + body + LIST + sector).next_multiple_of(MIB);
    let total = size / sector;
    protective(&mut head, 0xEE, 1, (total - 1).min(u32::MAX as u64));
    let mut entries = vec![0; LIST as usize];
    put(&mut entries, 0, &guid(kind.gpt));
    put(&mut entries, 16, &new_id());
    put(&mut entries, 32, &first.to_le_bytes());
    put(&mut entries, 40, &(first + body / sector - 1).to_le_bytes());
    for (i, c) in "Recovered volume".encode_utf16().enumerate() {
        put(&mut entries, 56 + i * 2, &c.to_le_bytes());
    }
    let disk = new_id();
    let header = |at: u64, other: u64, list_at: u64| {
        let mut h = vec![0; sector as usize];
        put(&mut h, 0, b"EFI PART");
        put(&mut h, 8, &0x1_0000u32.to_le_bytes());
        put(&mut h, 12, &92u32.to_le_bytes());
        for (o, v) in [
            (24, at),
            (32, other),
            (40, 2 + list),
            (48, total - 2 - list),
            (72, list_at),
        ] {
            put(&mut h, o, &v.to_le_bytes());
        }
        put(&mut h, 56, &disk);
        put(&mut h, 80, &128u32.to_le_bytes());
        put(&mut h, 84, &128u32.to_le_bytes());
        put(&mut h, 88, &crc32fast::hash(&entries).to_le_bytes());
        let sum = crc32fast::hash(&h[..92]);
        put(&mut h, 16, &sum.to_le_bytes());
        h
    };
    put(&mut head, sector as usize, &header(1, total - 1, 2));
    put(&mut head, 2 * sector as usize, &entries);
    let mut tail = entries.clone();
    tail.extend(header(total - 1, 1, total - 1 - list));
    Wrap {
        gpt: true,
        head,
        tail: (size - tail.len() as u64, tail),
        size,
    }
}

/// An MBR with one entry.
fn protective(b: &mut [u8], kind: u8, first: u64, count: u64) {
    // Old-style addresses that mean "use the numbers after this".
    put(b, 447, &[0xFE, 0xFF, 0xFF, kind, 0xFE, 0xFF, 0xFF]);
    put(b, 454, &(first as u32).to_le_bytes());
    put(b, 458, &(count as u32).to_le_bytes());
    put(b, 510, &[0x55, 0xAA]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::Result;
    use rx_partition::{read_table, Scheme};

    struct Shown(Wrap);
    impl BlockSource for Shown {
        fn size(&self) -> u64 {
            self.0.size
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<()> {
            let (at, tail) = &self.0.tail;
            for (i, b) in buf.iter_mut().enumerate() {
                let o = off + i as u64;
                *b = if o < MIB {
                    self.0.head[o as usize]
                } else if o >= *at {
                    tail[(o - at) as usize]
                } else {
                    0
                };
            }
            Ok(())
        }
        fn describe(&self) -> String {
            String::new()
        }
    }

    #[test]
    fn small_volumes_get_an_mbr() {
        let w = wrap(&unknown(), 5 * MIB + 100);
        assert_eq!(w.size, 7 * MIB);
        assert_ne!(w.head[440..444], [0; 4]);
        let t = read_table(&Shown(w)).unwrap();
        assert!(t.warnings.is_empty());
        let p = &t.partitions[0];
        assert_eq!((p.scheme.clone(), p.start_lba), (Scheme::Mbr, 2048));
        assert_eq!((p.sectors, p.type_id.as_str()), (5 * 2048 + 1, "0x07"));
    }

    #[test]
    fn large_volumes_get_a_gpt() {
        let len = 3 << 40;
        let t = read_table(&Shown(wrap(&unknown(), len))).unwrap();
        assert!(t.warnings.is_empty(), "{:?}", t.warnings);
        assert_eq!(
            (t.gpt_primary_ok, t.gpt_backup_ok),
            (Some(true), Some(true))
        );
        let p = &t.partitions[0];
        assert_eq!((p.offset(), p.len()), (MIB, len));
        assert_eq!(p.type_name, "Microsoft Basic Data");
    }

    #[test]
    fn large_sectors_get_a_gpt() {
        let w = wrap(
            &Kind {
                sector: 4096,
                ..unknown()
            },
            10 * MIB,
        );
        assert!(w.gpt);
        assert_eq!(&w.head[4096..4104], b"EFI PART");
        assert_eq!(w.tail.0 + w.tail.1.len() as u64, w.size);
        assert_eq!(&w.tail.1[16384..16392], b"EFI PART");
        assert!(w.tail.0 >= 11 * MIB);
    }
}
