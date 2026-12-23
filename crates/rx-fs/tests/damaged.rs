//! Volumes whose own numbers make no sense. Every one of these once made a
//! reader stop with an error of the program itself, or work without end.

use rx_fs::undelete::{Entry, Options, Progress};
use rx_media::{BlockSource, MemSource};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::Duration;

type Scan = fn(&dyn BlockSource, &Options, Progress) -> anyhow::Result<(String, Vec<Entry>)>;

/// Scan `data`, including the files in use. A refusal is as good as a result.
fn finishes(scan: Scan, data: Vec<u8>) -> Option<Vec<Entry>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let src = MemSource {
            name: "damaged".into(),
            data,
        };
        let opts = Options {
            include_live: true,
            ..Default::default()
        };
        let _ = tx.send(scan(&src, &opts, &mut |_, _, _| {}).ok().map(|r| r.1));
    });
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(found) => found,
        Err(RecvTimeoutError::Timeout) => panic!("the scan hangs"),
        Err(RecvTimeoutError::Disconnected) => panic!("the scan crashed"),
    }
}

fn put(d: &mut [u8], at: usize, b: &[u8]) {
    d[at..at + b.len()].copy_from_slice(b);
}

// ------------------------------------------------------------ ext

/// 16 blocks of 4 KiB in one group with 32 inodes.
fn ext() -> Vec<u8> {
    let mut d = vec![0u8; 65536];
    let sb = 1024;
    put(&mut d, sb, &32u32.to_le_bytes()); // inodes
    put(&mut d, sb + 4, &16u32.to_le_bytes()); // blocks
    put(&mut d, sb + 24, &2u32.to_le_bytes()); // block size
    put(&mut d, sb + 32, &8192u32.to_le_bytes()); // blocks per group
    put(&mut d, sb + 40, &32u32.to_le_bytes()); // inodes per group
    put(&mut d, sb + 56, &0xEF53u16.to_le_bytes());
    put(&mut d, 4096 + 8, &2u32.to_le_bytes()); // inode table
    d
}

#[test]
fn ext_descriptor_larger_than_a_block() {
    let mut d = ext();
    put(&mut d, 1024 + 96, &0x80u32.to_le_bytes()); // 64-bit
    put(&mut d, 1024 + 254, &0x4040u16.to_le_bytes());
    assert!(finishes(rx_fs::ext4::scan, d).is_some());
}

#[test]
fn ext_block_list_that_leads_to_itself() {
    let mut d = ext();
    let inode = 2 * 4096 + 11 * 128;
    put(&mut d, inode, &0x81A4u16.to_le_bytes()); // a file
    put(&mut d, inode + 26, &1u16.to_le_bytes()); // one name
    put(&mut d, inode + 108, &0x100u32.to_le_bytes()); // 1 TiB
    for i in 12..15 {
        put(&mut d, inode + 40 + i * 4, &3u32.to_le_bytes());
    }
    for at in (3 * 4096..4 * 4096).step_by(4) {
        put(&mut d, at, &3u32.to_le_bytes());
    }
    assert!(finishes(rx_fs::ext4::scan, d).is_some());
}

// ------------------------------------------------------------ NTFS

/// One stretch of clusters: a length of five bytes, a place of two.
fn run(len: u64, at: u16) -> Vec<u8> {
    let mut b = vec![0x25];
    b.extend(&len.to_le_bytes()[..5]);
    b.extend(at.to_le_bytes());
    b
}

/// Put file record `n` in place: its flags, and what its data attribute says.
fn record(d: &mut [u8], n: usize, flags: u16, size: u64, runs: &[u8]) {
    let r = &mut d[2048 + n * 1024..][..1024];
    put(r, 0, b"FILE");
    put(r, 4, &48u16.to_le_bytes());
    put(r, 6, &3u16.to_le_bytes());
    put(r, 0x14, &56u16.to_le_bytes());
    put(r, 0x16, &flags.to_le_bytes());
    put(r, 0x18, &1024u32.to_le_bytes());
    // The name "a", in the top folder.
    let a = &mut r[56..56 + 0x60];
    put(a, 0, &0x30u32.to_le_bytes());
    put(a, 4, &0x60u32.to_le_bytes());
    put(a, 0x10, &0x44u32.to_le_bytes());
    put(a, 0x14, &0x18u16.to_le_bytes());
    put(a, 0x18, &5u64.to_le_bytes());
    (a[0x58], a[0x59], a[0x5A]) = (1, 1, b'a');
    let a = &mut r[56 + 0x60..][..0x60];
    put(a, 0, &0x80u32.to_le_bytes());
    put(a, 4, &0x60u32.to_le_bytes());
    a[8] = 1;
    put(a, 0x20, &0x40u16.to_le_bytes());
    put(a, 0x30, &size.to_le_bytes());
    put(a, 0x40, runs);
    put(r, 56 + 0xC0, &[0xFF; 4]);
}

/// 512-byte clusters; the file table starts at cluster 4 and has 32 records.
fn ntfs() -> Vec<u8> {
    let mut d = vec![0u8; 65536];
    put(&mut d, 3, b"NTFS    ");
    put(&mut d, 11, &512u16.to_le_bytes());
    d[13] = 1;
    put(&mut d, 40, &127u64.to_le_bytes());
    put(&mut d, 48, &4u64.to_le_bytes());
    d[64] = 0xF6; // 1024 bytes
    put(&mut d, 510, &[0x55, 0xAA]);
    record(&mut d, 0, 1, 32768, &run(64, 4));
    d
}

const HUGE: u64 = (1 << 40) - 1;

#[test]
fn ntfs_file_table_out_of_reach() {
    let mut d = ntfs();
    d[55] = 0x37;
    assert!(finishes(rx_fs::ntfs::scan, d).is_none());
}

#[test]
fn ntfs_impossible_record_size() {
    let mut d = ntfs();
    d[64] = 0x80;
    assert!(finishes(rx_fs::ntfs::scan, d).is_none());
}

#[test]
fn ntfs_file_table_that_claims_to_be_enormous() {
    let mut d = ntfs();
    let mut runs = run(2, 4);
    runs.extend(run(HUGE, 1000));
    record(&mut d, 0, 1, 1 << 49, &runs);
    assert!(finishes(rx_fs::ntfs::scan, d).is_some());
}

#[test]
fn ntfs_file_that_claims_to_be_enormous() {
    let mut d = ntfs();
    record(&mut d, 30, 0, 1 << 49, &run(HUGE, 100));
    let found = finishes(rx_fs::ntfs::scan, d).unwrap();
    assert!(found.iter().any(|e| e.name == "a" && e.deleted));
}

#[test]
fn ntfs_map_of_free_space_that_claims_to_be_enormous() {
    let mut d = ntfs();
    record(&mut d, 6, 1, 1 << 49, &run(HUGE, 100));
    record(&mut d, 30, 0, 512, &run(1, 100));
    let found = finishes(rx_fs::ntfs::scan, d).unwrap();
    assert!(found.iter().any(|e| e.name == "a" && e.deleted));
}

// ------------------------------------------------------------ FAT

#[test]
fn fat_folder_of_deleted_files_that_claim_to_be_enormous() {
    // FAT16, 512-byte clusters, 512 places in the top folder.
    let mut d = vec![0u8; 8192 * 512];
    put(&mut d, 3, b"MSDOS5.0");
    put(&mut d, 11, &512u16.to_le_bytes());
    d[13] = 1;
    put(&mut d, 14, &1u16.to_le_bytes());
    d[16] = 1;
    put(&mut d, 17, &512u16.to_le_bytes());
    put(&mut d, 19, &8192u16.to_le_bytes());
    put(&mut d, 22, &32u16.to_le_bytes());
    put(&mut d, 510, &[0x55, 0xAA]);
    for i in 0..512 {
        let e = 33 * 512 + i * 32;
        put(&mut d, e, b"\xE5FILE   TXT\x20");
        put(&mut d, e + 26, &2u16.to_le_bytes());
        put(&mut d, e + 28, &u32::MAX.to_le_bytes());
    }
    assert_eq!(finishes(rx_fs::fat::scan, d).unwrap().len(), 512);
}

// ------------------------------------------------------------ XFS

fn xfs() -> Vec<u8> {
    let mut d = vec![0u8; 65536];
    put(&mut d, 0, b"XFSB");
    put(&mut d, 4, &4096u32.to_be_bytes());
    put(&mut d, 56, &128u64.to_be_bytes());
    put(&mut d, 84, &16u32.to_be_bytes()); // blocks per group
    put(&mut d, 88, &1u32.to_be_bytes()); // groups
    put(&mut d, 100, &0xB4A5u16.to_be_bytes());
    put(&mut d, 102, &512u16.to_be_bytes());
    put(&mut d, 104, &512u16.to_be_bytes());
    (d[123], d[124]) = (3, 4);
    d
}

#[test]
fn xfs_impossible_powers() {
    for (at, power) in [(123, 200), (192, 63)] {
        let mut d = xfs();
        d[at] = power;
        assert!(finishes(rx_fs::xfs::scan, d).is_none());
    }
}

#[test]
fn xfs_more_groups_than_there_is_room_for() {
    let mut d = xfs();
    put(&mut d, 84, &1u32.to_be_bytes());
    put(&mut d, 88, &u32::MAX.to_be_bytes());
    finishes(rx_fs::xfs::scan, d);
}

// ------------------------------------------------------------ UDF

#[test]
fn udf_partition_that_claims_to_be_enormous() {
    const S: usize = 2048;
    let mut d = vec![0u8; 260 * S];
    let anchor = 256 * S;
    put(&mut d, anchor + 12, &256u32.to_le_bytes());
    put(&mut d, anchor + 16, &(2 * S as u32).to_le_bytes());
    put(&mut d, anchor + 20, &32u32.to_le_bytes());
    // The partition starts at sector 40.
    let p = 32 * S;
    put(&mut d, p + 188, &40u32.to_le_bytes());
    put(&mut d, p + 192, &u32::MAX.to_le_bytes());
    // The volume: one plain partition, its list of files in block 0.
    let v = 33 * S;
    put(&mut d, v + 212, &(S as u32).to_le_bytes());
    put(&mut d, v + 248, &(S as u32).to_le_bytes());
    put(&mut d, v + 264, &6u32.to_le_bytes());
    put(&mut d, v + 440, &[1, 6, 1, 0, 0, 0]);
    put(&mut d, 40 * S + 404, &1u32.to_le_bytes());
    for (at, kind) in [(anchor, 2u16), (p, 5), (v, 6), (40 * S, 256)] {
        put(&mut d, at, &kind.to_le_bytes());
        d[at + 4] = (0..16).fold(0u8, |s, i| s.wrapping_add(d[at + i]));
    }
    assert!(finishes(rx_fs::optical::scan, d).unwrap().is_empty());
}
