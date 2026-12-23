use super::*;
use rx_media::MemSource;

const B: usize = BLOCK as usize;

fn put(d: &mut [u8], at: usize, b: &[u8]) {
    d[at..at + b.len()].copy_from_slice(b);
}

fn piece(d: &mut [u8], n: usize, kind: u32, inside: u64) {
    d[n * B..(n + 1) * B].fill(0);
    put(d, n * B, &ID);
    put(d, n * B + 16, &1u32.to_le_bytes());
    put(d, n * B + 20, &kind.to_le_bytes());
    put(d, n * B + 24, &(inside * BLOCK).to_le_bytes());
    put(d, n * B + 32, &(n * B).to_le_bytes());
}

/// A copy with its header in block `n`, which kept block `home` right after
/// its own records.
fn store(d: &mut [u8], n: usize, home: u64) {
    piece(d, n, 4, 0);
    d[n * B + 144..n * B + 160].fill(n as u8);
    piece(d, n + 1, 3, 1);
    let e = (n + 1) * B + 128;
    put(d, e, &(home * BLOCK).to_le_bytes());
    put(d, e + 8, &(3 * BLOCK).to_le_bytes());
    put(d, e + 16, &((n as u64 + 3) * BLOCK).to_le_bytes());
    piece(d, n + 2, 5, 2);
    let e = (n + 2) * B + 128;
    put(d, e, &((n as u64 + 3) * BLOCK).to_le_bytes());
    put(d, e + 8, &(3 * BLOCK).to_le_bytes());
    put(d, e + 16, &(4 * BLOCK).to_le_bytes());
}

struct Info<'a> {
    flags: u16,
    lsn: u64,
    name: &'a str,
    created: u64,
    changed: u64,
    /// First block and how many.
    at: (u8, u8),
}

/// A file record in the table, which is in blocks 1 and 2.
fn record(d: &mut [u8], no: usize, f: Info) {
    let mut r = vec![0u8; 1024];
    put(&mut r, 0, b"FILE");
    put(&mut r, 4, &[48, 0, 3, 0]);
    put(&mut r, 8, &f.lsn.to_le_bytes());
    put(&mut r, 16, &[1, 0, 1, 0, 56, 0]);
    put(&mut r, 22, &f.flags.to_le_bytes());
    let mut o = 56;
    let mut attr = |kind: u32, v: &[u8]| {
        let len = (24 + v.len()).next_multiple_of(8);
        put(&mut r, o, &kind.to_le_bytes());
        put(&mut r, o + 4, &(len as u32).to_le_bytes());
        put(&mut r, o + 16, &(v.len() as u32).to_le_bytes());
        r[o + 20] = 24;
        put(&mut r, o + 24, v);
        o += len;
    };
    let mut v = [0u8; 48];
    put(&mut v, 0, &f.created.to_le_bytes());
    put(&mut v, 8, &f.changed.to_le_bytes());
    attr(0x10, &v);
    let mut v = vec![0u8; 0x42];
    v[0] = 5;
    put(&mut v, 8, &f.created.to_le_bytes());
    v[0x40] = f.name.len() as u8;
    v.extend(f.name.encode_utf16().flat_map(u16::to_le_bytes));
    attr(0x30, &v);
    if f.at.1 > 0 {
        put(&mut r, o, &0x80u32.to_le_bytes());
        put(&mut r, o + 4, &[72, 0, 0, 0, 1]);
        r[o + 0x20] = 64;
        put(&mut r, o + 0x30, &(f.at.1 as u64 * BLOCK).to_le_bytes());
        // Clusters of 4 KiB.
        put(&mut r, o + 64, &[0x21, f.at.1 * 4, f.at.0 * 4, 0]);
        o += 72;
    }
    put(&mut r, o, &[0xFF; 4]);
    put(&mut r, 24, &(o as u32 + 8).to_le_bytes());
    put(&mut r, 44, &(no as u32).to_le_bytes());
    r[48] = 1;
    for end in [510, 1022] {
        r[end] = 1;
    }
    put(d, B + no * 1024, &r);
}

fn info(name: &str, at: (u8, u8)) -> Info<'_> {
    Info {
        flags: 1,
        lsn: 50,
        name,
        created: 400,
        changed: 500,
        at,
    }
}

fn name(n: u8) -> String {
    format!(
        "{{{}}}{{3808876b-c176-4e48-b7ae-04046e6cc752}}",
        guid(&[n; 16])
    )
}

fn in_use(d: &mut [u8], cluster: usize) {
    d[3 * B + cluster / 8] |= 1 << (cluster % 8);
}

/// 64 blocks, where block n holds the byte n. Two copies were made at 1000
/// and 2000 and deleted at 3000. The first kept block 10, the other 11.
fn volume() -> Vec<u8> {
    let mut d: Vec<u8> = (0..64 * B).map(|i| (i / B) as u8).collect();
    d[..4 * B].fill(0);
    put(&mut d, 3, b"NTFS    ");
    put(&mut d, 11, &[0, 2, 8]);
    d[0x30] = 4;
    d[0x40] = -10i8 as u8;
    put(&mut d, 510, &[0x55, 0xAA]);
    put(&mut d, HEADER as usize, &ID);
    d[HEADER as usize + 20] = 1;
    record(&mut d, 0, info("$MFT", (1, 2)));
    record(&mut d, 6, info("$Bitmap", (3, 1)));
    record(&mut d, 24, info("doc.bin", (10, 1)));
    record(&mut d, 25, info("big.bin", (11, 1)));
    for (no, at, time, lsn) in [(26, 30, 1000, 100), (27, 40, 2000, 110)] {
        let n = name(at);
        let f = Info {
            flags: 0,
            lsn,
            created: time,
            changed: time,
            ..info(&n, (at, 7))
        };
        record(&mut d, no, f);
    }
    let f = Info {
        flags: 3,
        lsn: 111,
        changed: 3000,
        ..info("System Volume Information", (0, 0))
    };
    record(&mut d, 28, f);
    for c in (0..16).chain(40..48) {
        in_use(&mut d, c);
    }
    store(&mut d, 30, 10);
    store(&mut d, 40, 11);
    d
}

fn source(d: &[u8]) -> MemSource {
    MemSource {
        name: "test".into(),
        data: d.to_vec(),
    }
}

/// What a copy shows at this place.
fn at(src: &MemSource, c: &Rebuilt, place: usize) -> Option<u8> {
    let view = View {
        stores: c.chain.clone(),
        tables: c.tables.clone(),
        ..Default::default()
    };
    let mut b = [0];
    let seen = Seen {
        vol: src,
        view: &view,
    };
    seen.read_at(place as u64, &mut b).ok()?;
    Some(b[0])
}

fn look(d: &[u8]) -> (MemSource, Vec<Rebuilt>) {
    let src = source(d);
    let found = find(&src, vec![], &mut |_| {});
    (src, found)
}

fn says(c: &Rebuilt, what: &str) -> bool {
    c.note.as_ref().is_some_and(|n| n.contains(what))
}

#[test]
fn deleted_copies_are_found() {
    let (src, f) = look(&volume());
    assert_eq!(f.len(), 2);
    for c in &f {
        assert_eq!((c.complete, c.note.clone()), (100, None));
    }
    assert_eq!(f[0].chain[0].time, 1000);
    assert_eq!(f[0].chain[0].id, guid(&[30; 16]));
    let see = |c| [10, 11, 12].map(|n| at(&src, c, n * B));
    assert_eq!(see(&f[0]), [Some(33), Some(43), Some(12)]);
    assert_eq!(see(&f[1]), [Some(10), Some(43), Some(12)]);
}

#[test]
fn reused_space_is_reported() {
    let mut d = volume();
    // One cluster of what the first copy kept belongs to a file now.
    in_use(&mut d, 33 * 4 + 1);
    let (src, f) = look(&d);
    assert_eq!(at(&src, &f[0], 10 * B), Some(33));
    assert_eq!(at(&src, &f[0], 10 * B + 4096), None);
    assert_eq!(at(&src, &f[0], 10 * B + 8192), Some(33));
    assert!(f[0].complete < 100 && says(&f[0], "16 KB of its old data was overwritten"));
    assert_eq!(f[1].complete, 100);

    // The same for a file that came later and is gone again.
    let mut d = volume();
    let gone = Info {
        flags: 0,
        lsn: 200,
        created: 4000,
        changed: 4000,
        ..info("gone.tmp", (43, 1))
    };
    record(&mut d, 29, gone);
    let (src, f) = look(&d);
    assert_eq!(at(&src, &f[0], 11 * B), None);
    assert_eq!(at(&src, &f[1], 11 * B), None);
    assert_eq!(at(&src, &f[0], 10 * B), Some(33));

    // Another copy's records are in the way.
    let mut d = volume();
    piece(&mut d, 33, 6, 9);
    let (src, f) = look(&d);
    assert_eq!(at(&src, &f[0], 10 * B), None);
}

#[test]
fn later_changes_are_not_taken_for_old_contents() {
    let mut d = volume();
    let encrypted = Info {
        lsn: 200,
        changed: 4000,
        ..info("doc.bin.locked", (10, 1))
    };
    record(&mut d, 24, encrypted);
    let (src, f) = look(&d);
    // The first copy kept it; the second one never had to.
    assert_eq!(at(&src, &f[0], 10 * B), Some(33));
    assert_eq!(at(&src, &f[1], 10 * B), None);
    assert_eq!(at(&src, &f[1], 11 * B), Some(43));
    assert!(f[1].complete < 100 && says(&f[1], "changed after it was deleted"));

    // A small file that did not exist back then is left out.
    let mut d = volume();
    let note = Info {
        lsn: 200,
        created: 4000,
        changed: 4000,
        ..info("readme.txt", (12, 1))
    };
    record(&mut d, 30, note);
    let (src, f) = look(&d);
    assert_eq!(at(&src, &f[1], B + 30 * 1024), Some(0));
    assert_eq!(at(&src, &f[1], B + 25 * 1024), Some(b'F'));
}

#[test]
fn a_missing_list_is_reported() {
    let mut d = volume();
    d[41 * B..42 * B].fill(7);
    let changed = Info {
        changed: 1500,
        ..info("big.bin", (11, 1))
    };
    record(&mut d, 25, changed);
    let (src, f) = look(&d);
    assert_eq!(f.len(), 1);
    assert!(f[0].complete < 100 && says(&f[0], "part of its list is missing"));
    // The other copy had this one, so what is there now is not the old one.
    assert_eq!(at(&src, &f[0], 11 * B), None);
    assert_eq!(at(&src, &f[0], 10 * B), Some(33));

    // Half a list, with nonsense in it.
    let mut d = volume();
    put(&mut d, 31 * B + 128 + 32, &[9; 32]);
    let (_, f) = look(&d);
    assert!(f[0].complete < 100 && says(&f[0], "part of its list is missing"));
}

#[test]
fn without_a_file_table_nothing_is_promised() {
    let mut d = volume();
    d[3..11].fill(0);
    let (src, f) = look(&d);
    assert_eq!(f.len(), 2);
    assert!(f.iter().all(|c| c.complete < 100));
    assert!(says(&f[0], "could not check") && says(&f[0], "date is unknown"));
    assert_eq!(at(&src, &f[0], 10 * B), Some(33));
}

#[test]
fn live_copies_keep_their_numbers() {
    let mut d = volume();
    put(&mut d, HEADER as usize + 48, &(20 * BLOCK).to_le_bytes());
    piece(&mut d, 20, 2, 0);
    let e = 20 * B + 128;
    d[e] = 2;
    d[e + 16..e + 32].fill(50);
    put(&mut d, e + 48, &5000u64.to_le_bytes());
    d[e + 128] = 3;
    put(&mut d, e + 136, &(51 * BLOCK).to_le_bytes());
    d[e + 144..e + 160].fill(50);
    put(&mut d, e + 160, &(50 * BLOCK).to_le_bytes());
    store(&mut d, 50, 12);
    let n = name(50);
    let live = Info {
        created: 5000,
        changed: 5000,
        lsn: 300,
        ..info(&n, (50, 7))
    };
    record(&mut d, 31, live);

    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("vol.img");
    std::fs::write(&p, &d).unwrap();
    assert_eq!(list(&p).unwrap().len(), 1);
    assert_eq!(search(&p, &mut |_, _| {}).unwrap(), 2);
    let all = list(&p).unwrap();
    let kinds: Vec<_> = all.iter().map(|s| (s.number, s.deleted)).collect();
    assert_eq!(kinds, [(1, false), (2, true), (3, true)]);
    let see = |n: usize| {
        let s = show(&p, n).unwrap();
        assert!(s.shown && list(&p).unwrap()[n - 1].shown);
        let src = FileSource::open(&p).unwrap();
        [10, 11, 12].map(|b| src.read_vec(b * BLOCK, 1).unwrap()[0])
    };
    assert_eq!(see(1), [10, 11, 53]);
    assert_eq!(see(2), [33, 43, 53]);
    assert_eq!(see(3), [10, 43, 53]);
    assert!(hide(&p));
    // A drive that changed has to be searched again.
    d[100] = 1;
    std::fs::write(&p, &d).unwrap();
    assert_eq!(list(&p).unwrap().len(), 1);
}

fn trust(c: &Rebuilt, n: usize) -> Trust {
    let view = View {
        stores: c.chain.clone(),
        tables: c.tables.clone(),
        ..Default::default()
    };
    view.trust((n * B) as u64, BLOCK)
}

#[test]
fn what_cannot_be_vouched_for_is_marked() {
    let (_, f) = look(&volume());
    for n in [10, 11, 12] {
        assert_eq!(trust(&f[0], n), Trust::Good);
    }
    // New files took the records of the copies' files.
    let mut d = volume();
    for no in [26, 27] {
        let new = Info {
            lsn: 200,
            created: 4000,
            changed: 4000,
            ..info("new.txt", (0, 0))
        };
        record(&mut d, no, new);
    }
    let (_, f) = look(&d);
    for n in [10, 11, 12] {
        assert_eq!(trust(&f[0], n), Trust::Unsure);
    }
    assert!(f[0].complete < 100 && says(&f[0], "marked as not certain"));

    // The copies' own records are there, but a file came and went.
    let mut d = volume();
    let gone = Info {
        flags: 0,
        lsn: 200,
        created: 4000,
        changed: 4000,
        ..info("gone.tmp", (20, 1))
    };
    record(&mut d, 29, gone);
    let (_, f) = look(&d);
    assert_eq!(trust(&f[1], 11), Trust::Unsure);
    assert_eq!(trust(&f[1], 12), Trust::Unsure);
    // This one stayed with its file all the time.
    assert_eq!(trust(&f[1], 10), Trust::Good);
    assert_eq!(trust(&f[1], 20), Trust::Lost);
}

#[test]
fn a_lost_part_of_the_file_table_does_not_hide_the_rest() {
    for home in [1, 2] {
        let mut d = volume();
        store(&mut d, 30, home);
        for c in 0..4 {
            in_use(&mut d, 33 * 4 + c);
        }
        let changed = Info {
            changed: 1500,
            ..info("later.bin", (0, 0))
        };
        record(&mut d, 30, changed);
        let (src, f) = look(&d);
        assert!(says(&f[0], "part of its file table was overwritten"));
        // The records of the filesystem itself are taken from what is there
        // now, and so are those of files that did not change since.
        let no = if home == 1 { 0 } else { 24 };
        assert_eq!(at(&src, &f[0], B + no * 1024), Some(b'F'));
        assert_eq!(trust(&f[0], home as usize), Trust::Lost);
        if home == 2 {
            assert_eq!(at(&src, &f[0], B + 30 * 1024), Some(0));
        }
        assert_eq!(at(&src, &f[0], 11 * B), Some(43));
    }
}

#[test]
fn damage_does_no_harm() {
    let good = volume();
    let used: Vec<usize> = (0..good.len())
        .step_by(8)
        .filter(|&i| ![4, 10].contains(&(i / B)) && good[i] as usize != i / B)
        .collect();
    let mut x = 1u64;
    let mut random = |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as usize % n
    };
    for _ in 0..400 {
        let mut d = good.clone();
        for _ in 0..random(12) + 1 {
            let i = used[random(used.len())] + random(8);
            d[i] = [0, 1, 0x7F, 0xFF, random(256) as u8][random(5)];
        }
        let (src, f) = look(&d);
        for c in &f {
            for n in (0..64 * B).step_by(4096) {
                let _ = at(&src, c, n);
            }
        }
    }
}
