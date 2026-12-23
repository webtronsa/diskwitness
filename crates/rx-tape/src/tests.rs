use super::*;
use std::cell::RefCell;
use std::collections::BTreeMap;

fn tap(blocks: &[Option<&[u8]>]) -> Vec<u8> {
    let mut out = Vec::new();
    for b in blocks {
        let Some(b) = b else {
            out.extend([0; 4]);
            continue;
        };
        out.extend((b.len() as u32).to_le_bytes());
        out.extend(*b);
        out.extend(&[0][..b.len() % 2]);
        out.extend((b.len() as u32).to_le_bytes());
    }
    out
}

fn reel(name: &str, data: &[u8]) -> (tempfile::TempDir, Box<dyn Reel>) {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join(name);
    std::fs::write(&p, data).unwrap();
    let r = open(&p, 512).unwrap().remove(0);
    (dir, r)
}

fn objects(r: &mut dyn Reel) -> Vec<Object> {
    let mut all = Vec::new();
    loop {
        match r.read().unwrap() {
            Object::End => return all,
            o => all.push(o),
        }
    }
}

/// Everything saved, by path below the folder, and all problems and notes.
fn extract(tapes: &[&[u8]], older: bool) -> (BTreeMap<String, Vec<u8>>, String) {
    let out = tempfile::tempdir().unwrap();
    let root = out.path().join("deep").join("out");
    let said = RefCell::new(String::new());
    let mut held = Vec::new();
    let mut reels = Vec::new();
    for t in tapes {
        let (d, r) = reel("t.tap", t);
        held.push(d);
        reels.push(r);
    }
    let mut save = Save::new(
        Some(&root),
        |_| true,
        |e, problem, _| {
            if let Some(p) = problem {
                said.borrow_mut().push_str(&format!("{}: {p}\n", e.path));
            }
        },
        |n| said.borrow_mut().push_str(&(n + "\n")),
    )
    .unwrap();
    read(&mut reels, &Options { older }, &mut save).unwrap();
    drop(save);
    // Nothing may appear next to the folder.
    assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_dir(out.path().join("deep")).unwrap().count(),
        1
    );
    let mut files = BTreeMap::new();
    let mut todo = vec![root.clone()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                todo.push(p);
            } else {
                let name = p.strip_prefix(&root).unwrap().to_string_lossy();
                files.insert(name.replace('\\', "/"), std::fs::read(&p).unwrap());
            }
        }
    }
    (files, said.into_inner())
}

fn tar_header(name: &str, size: u64, kind: u8, change: impl Fn(&mut [u8])) -> Vec<u8> {
    let mut h = vec![0u8; 512];
    h[..name.len()].copy_from_slice(name.as_bytes());
    h[100..108].copy_from_slice(b"0000644\0");
    h[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    h[136..148].copy_from_slice(b"14000000000\0");
    h[156] = kind;
    h[257..265].copy_from_slice(b"ustar\x0000");
    change(&mut h);
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|c| *c as u32).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

fn tar_file(name: &str, data: &[u8]) -> Vec<u8> {
    let mut f = tar_header(name, data.len() as u64, b'0', |_| {});
    f.extend(data);
    f.resize(f.len().next_multiple_of(512), 0);
    f
}

#[test]
fn tap_images() {
    let (_d, mut r) = reel("a", &tap(&[Some(b"abc"), None, Some(b"defg"), None]));
    let want = vec![
        Object::Data(b"abc".to_vec()),
        Object::Mark,
        Object::Data(b"defg".to_vec()),
        Object::Mark,
    ];
    assert_eq!(objects(r.as_mut()), want);
    r.seek(0, 2).unwrap();
    assert_eq!(r.read().unwrap(), want[2]);
    r.seek(0, 0).unwrap();
    assert!(r.to_mark().unwrap());
    assert_eq!(r.block(), 2);
    assert!(r.seek(0, 50).is_err());

    // Without the padding byte.
    let mut d = b"\x03\0\0\0abc\x03\0\0\0".to_vec();
    d.extend(tap(&[Some(b"xy")]));
    let (_d, mut r) = reel("b.tap", &d);
    assert_eq!(objects(r.as_mut()).len(), 2);

    // A bad block, an erased gap, a private record and the end marker.
    let mut d = tap(&[Some(b"ab")]);
    d.extend([0, 0, 0, 0x80, 0, 0, 0, 0x80]);
    d.extend([0xfe, 0xff, 0xff, 0xff]);
    d.extend(b"\x02\0\0\x10zz\x02\0\0\x10");
    d.extend(b"\x02\0\0\x80cd\x02\0\0\x80");
    d.extend([0xff; 4]);
    d.extend(tap(&[Some(b"no")]));
    let (_d, mut r) = reel("c", &d);
    assert_eq!(
        objects(r.as_mut()),
        [
            Object::Data(b"ab".to_vec()),
            Object::Bad(vec![]),
            Object::Bad(b"cd".to_vec())
        ]
    );
}

#[test]
fn damaged_tap_goes_on() {
    let blocks: Vec<Vec<u8>> = (0..9u8).map(|i| vec![i + 1; 100]).collect();
    let all: Vec<Option<&[u8]>> = blocks.iter().map(|b| Some(&b[..])).collect();
    let good = tap(&all);
    // Both lengths between blocks 3 and 4 are gone.
    let mut d = good.clone();
    d[4 * 108 - 4..4 * 108 + 4].fill(0xaa);
    let (_d, mut r) = reel("a.tap", &d);
    let o = objects(r.as_mut());
    assert_eq!(o.len(), 9, "lost blocks keep their number");
    assert_eq!(o[8], Object::Data(blocks[8].clone()));
    assert_eq!(o.iter().filter(|o| matches!(o, Object::Bad(_))).count(), 2);
    assert!(!r.notes().is_empty());
    r.seek(0, 6).unwrap();
    assert_eq!(r.read().unwrap(), Object::Data(blocks[6].clone()));

    // Cut off in the middle of a block.
    let (_d, mut r) = reel("b.tap", &good[..450]);
    let o = objects(r.as_mut());
    assert_eq!(o.len(), 5);
    assert_eq!(o[4], Object::Bad(vec![5; 14]));
}

#[test]
fn names_cannot_escape() {
    for (name, unix, windows) in [
        ("..", "_", "_"),
        (".", "_", "_"),
        ("a:b", "a:b", "a_b"),
        ("a\\..\\b", "a\\..\\b", "a_.._b"),
        ("NUL", "NUL", "_NUL"),
        ("com1.txt", "com1.txt", "_com1.txt"),
        ("console", "console", "console"),
        ("dot. ", "dot. ", "dot_"),
        ("...", "...", "_"),
    ] {
        assert_eq!(clean(name, false), unix);
        assert_eq!(clean(name, true), windows);
    }
    assert!(clean(&"ü".repeat(300), true).len() <= 200);

    let mut t = Vec::new();
    for n in [
        "../../up",
        "/etc/passwd",
        "a/../../b",
        "C:\\x",
        "same",
        "same",
    ] {
        t.extend(tar_file(n, n.as_bytes()));
    }
    // A link to the outside, then a file through it.
    t.extend(tar_header("way", 0, b'2', |h| {
        h[157..163].copy_from_slice(b"../../");
    }));
    t.extend(tar_file("way/out", b"through"));
    // A file where a folder is wanted.
    t.extend(tar_file("same/inner", b"inner"));
    t.extend([0; 1024]);
    let (files, _) = extract(&[&t], false);
    assert_eq!(files["_/_/up"], b"../../up");
    assert_eq!(files["etc/passwd"], b"/etc/passwd");
    assert_eq!(files["a/_/_/b"], b"a/../../b");
    assert_eq!(files["same (2)"], b"same");
    assert_eq!(files["same (3)/inner"], b"inner");
    assert_eq!(files["way/out"], b"through");
    assert_eq!(files.len(), 8);
}

#[test]
fn tar_damage_and_size_lies() {
    let mut t = tar_file("one", &[1; 700]);
    let second = t.len();
    t.extend(tar_file("two", &[2; 700]));
    t.extend(tar_file("three", &[3; 700]));
    t.extend([0; 1024]);
    let mut d = t.clone();
    d[second + 3] = b'!';
    let (files, said) = extract(&[&d], false);
    assert_eq!(files.len(), 2);
    assert_eq!(files["three"], [3; 700]);
    assert!(said.contains("damage"), "{said}");

    // One lost block in the middle of a file.
    let blocks: Vec<Option<&[u8]>> = t.chunks(512).map(Some).collect();
    let mut d = tap(&blocks[..2]);
    d.extend([0, 0, 0, 0x80, 0, 0, 0, 0x80]);
    d.extend(tap(&blocks[3..]));
    let (files, said) = extract(&[&d], false);
    assert_eq!(files.len(), 3);
    assert_eq!(files["one"][..512], [1; 512]);
    assert_eq!(files["one"][512..], [0; 188]);
    assert!(said.contains("one: damaged"), "{said}");

    let mut huge = tar_header("huge", 0, b'0', |h| {
        h[124..136].copy_from_slice(b"\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff");
    });
    huge.extend(tar_header("big", 0, b'0', |h| {
        h[124..136].copy_from_slice(b"77777777777\0");
    }));
    huge.extend(b"end");
    let (files, said) = extract(&[&huge], false);
    assert_eq!(files["big"], b"end");
    assert!(said.contains("big: the end is missing"), "{said}");
}

#[test]
fn tar_over_two_tapes() {
    let data: Vec<u8> = (0..3000u32).map(|i| i as u8).collect();
    let mut one = tar_header("dir/file", 3000, b'0', |_| {});
    one.extend(&data[..1024]);
    let mut two = tar_header("dir/file", 3000 - 1024, b'M', |h| {
        h[257..265].copy_from_slice(b"ustar  \0");
        h[369..381].copy_from_slice(format!("{:011o}\0", 1024).as_bytes());
    });
    two.extend(&data[1024..]);
    two.resize(two.len().next_multiple_of(512) + 1024, 0);
    let (files, said) = extract(&[&one, &two], false);
    assert_eq!(files.len(), 1, "{said}");
    assert_eq!(files["dir/file"], data);
    let (files, said) = extract(&[&one], false);
    assert_eq!(files["dir/file"], data[..1024]);
    assert!(said.contains("the end is missing"));
}

#[test]
fn lzs_unpacks() {
    assert_eq!(lzs::unpack(&[0x20, 0xe0, 0x5c, 0x00], 4).unwrap(), b"AAAA");
    // Reaching back before the start.
    assert!(lzs::unpack(&[0xe0, 0x5c, 0, 0], 4).is_none());
    assert!(lzs::unpack(&[], 4).is_none());
}

fn index(generation: u32, files: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?><ltfsindex version=\"2.4.0\"><generationnumber>{generation}</generationnumber>\
         <directory><name>VOL</name><contents><directory><name>d &amp; e</name><contents>{files}</contents></directory></contents></directory></ltfsindex>"
    )
}

fn ltfs_file(name: &str, block: u64, len: usize) -> String {
    format!(
        "<file><name percentencoded=\"true\">{name}</name><length>{len}</length><modifytime>2026-03-01T12:30:00.5Z</modifytime>\
         <extentinfo><extent><fileoffset>0</fileoffset><partition>b</partition><startblock>{block}</startblock>\
         <byteoffset>1</byteoffset><bytecount>{len}</bytecount></extent></extentinfo></file>"
    )
}

#[test]
fn ltfs_brings_back_deleted_files() {
    let label = b"<?xml version=\"1.0\"?><ltfslabel><volumeuuid>u</volumeuuid><location><partition>b</partition></location><blocksize>8</blocksize></ltfslabel>";
    let first = index(
        1,
        &(ltfs_file("gone%2Etxt", 4, 10) + &ltfs_file("kept", 7, 3)),
    );
    let second = index(2, &ltfs_file("kept", 7, 3));
    let blocks: [Option<&[u8]>; 13] = [
        Some(b"VOL1"),
        None,
        Some(label),
        None,
        Some(b".0123456"),
        Some(b"789"),
        None,
        // Block 7 is data after an index in a real volume; the order is free.
        Some(b".abc"),
        None,
        Some(first.as_bytes()),
        None,
        Some(second.as_bytes()),
        None,
    ];
    let (files, said) = extract(&[&tap(&blocks)], false);
    assert_eq!(files.len(), 1, "{said}");
    assert_eq!(files["d & e/kept"], b"abc");
    assert!(said.contains("1 deleted or older"), "{said}");
    let (files, _) = extract(&[&tap(&blocks)], true);
    assert_eq!(files["deleted and older/d & e/gone.txt"], b"0123456789");

    // The newest index is damaged: the one before it counts.
    let mut b = blocks;
    b[11] = Some(&second.as_bytes()[..second.len() - 30]);
    let (files, said) = extract(&[&tap(&b)], false);
    assert_eq!(files.len(), 2);
    assert_eq!(files["d & e/gone.txt"], b"0123456789");
    assert!(said.contains("damaged"), "{said}");
}

fn mtf_sum(b: &mut [u8], n: usize) {
    let x = b[..n].chunks(2).fold(0, |x, w| x ^ le16(w, 0));
    b[n..n + 2].copy_from_slice(&x.to_le_bytes());
}

fn mtf_block(id: &[u8; 4], again: bool, name_at: usize, name: &str, number: u32) -> Vec<u8> {
    let mut b = vec![0u8; 100];
    b[..4].copy_from_slice(id);
    b[4] = again as u8;
    b[48] = 2;
    b[62] = 1;
    let wide: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    if name_at > 0 {
        b[76] = 1;
        b[80..84].copy_from_slice(&number.to_le_bytes());
        b[name_at..name_at + 2].copy_from_slice(&(wide.len() as u16).to_le_bytes());
        b[name_at + 2..name_at + 4].copy_from_slice(&100u16.to_le_bytes());
    }
    b.extend(wide);
    b.resize(b.len().next_multiple_of(4), 0);
    let n = b.len() as u16;
    b[8..10].copy_from_slice(&n.to_le_bytes());
    if id == b"TAPE" {
        b[84..86].copy_from_slice(&512u16.to_le_bytes());
    }
    mtf_sum(&mut b, 50);
    b
}

fn mtf_stream(id: &[u8; 4], format: u16, len: usize, data: &[u8]) -> Vec<u8> {
    let mut s = vec![0u8; 22];
    s[..4].copy_from_slice(id);
    s[6..8].copy_from_slice(&format.to_le_bytes());
    s[8..16].copy_from_slice(&(len as u64).to_le_bytes());
    mtf_sum(&mut s, 20);
    s.extend(data);
    s
}

/// A block with its streams, filled up to a multiple of 512.
fn mtf_whole(mut b: Vec<u8>, streams: &[Vec<u8>]) -> Vec<u8> {
    for s in streams {
        b.extend(s);
        b.resize(b.len().next_multiple_of(4), 0);
    }
    let pad = (b.len() + 22).next_multiple_of(512) - b.len() - 22;
    b.extend(mtf_stream(b"SPAD", 0, pad, &vec![0; pad]));
    b
}

#[test]
fn mtf_files_and_damage() {
    let start = [
        mtf_whole(mtf_block(b"TAPE", false, 0, "", 0), &[]),
        mtf_whole(mtf_block(b"SSET", false, 0, "", 0), &[]),
        mtf_whole(mtf_block(b"VOLB", false, 56, "C:", 0), &[]),
        mtf_whole(mtf_block(b"DIRB", false, 80, "a\0b\0", 0), &[]),
    ]
    .concat();
    let data: Vec<u8> = (0..2000u32).map(|i| (i / 7) as u8).collect();
    let mut sum = [0u8; 4];
    data.iter().enumerate().for_each(|(i, c)| sum[i % 4] ^= c);
    let mut packed = vec![0u8; 24];
    packed[..2].copy_from_slice(b"FH");
    packed[12] = 4;
    packed[16] = 3;
    mtf_sum(&mut packed, 22);
    packed.extend([0x20, 0xe0, 0x5c]);
    let whole = mtf_whole(
        mtf_block(b"FILE", false, 84, "one.bin", 1),
        &[
            mtf_stream(b"STAN", 1 << 5, data.len(), &data),
            mtf_stream(b"CSUM", 0, 4, &sum),
            mtf_stream(b"ADAT", 0, 10, b"\x04\0\0\0x\0y\0hi"),
        ],
    );
    let small = mtf_whole(
        mtf_block(b"FILE", false, 84, "two", 2),
        &[mtf_stream(b"STAN", 1 << 4, packed.len(), &packed)],
    );
    let t = [&start[..], &whole, &small].concat();
    let (files, said) = extract(&[&t], false);
    assert_eq!(files["set 1/C/a/b/one.bin"], data, "{said}");
    assert_eq!(files["set 1/C/a/b/two"], b"AAAA", "{said}");
    assert_eq!(files.len(), 3);
    assert!(!said.contains("damaged"), "{said}");

    let mut d = t.clone();
    d[start.len() + 600] ^= 1;
    let (_, said) = extract(&[&d], false);
    assert!(said.contains("checksum does not match"), "{said}");
    let mut d = t.clone();
    d[start.len()] = 0;
    let (files, said) = extract(&[&d], false);
    assert_eq!(files["set 1/C/a/b/two"], b"AAAA", "{said}");
    assert!(said.contains("MTF: damage"), "{said}");

    // The same file over two tapes, cut where a block could start.
    let head = mtf_block(b"FILE", false, 84, "one.bin", 1);
    let mut file = [head, mtf_stream(b"STAN", 0, data.len(), &data)].concat();
    let cut = 1024;
    let done = data.len() - (file.len() - cut);
    file.truncate(cut);
    let end = mtf_whole(mtf_block(b"EOTM", false, 0, "", 0), &[]);
    let one = [&start[..], &file, &end].concat();
    let mut rest = [
        mtf_block(b"FILE", true, 84, "one.bin", 1),
        mtf_stream(b"STAN", 1, data.len() - done, &[]),
    ]
    .concat();
    rest.resize(512, 0);
    rest.extend(&data[done..]);
    let mut two = [
        mtf_whole(mtf_block(b"TAPE", true, 0, "", 0), &[]),
        mtf_whole(mtf_block(b"SSET", true, 0, "", 0), &[]),
        mtf_whole(mtf_block(b"VOLB", true, 56, "C:", 0), &[]),
        mtf_whole(mtf_block(b"DIRB", true, 80, "a\0b\0", 0), &[]),
    ]
    .concat();
    two.extend(mtf_whole(rest, &[]));
    let (files, said) = extract(&[&one, &two], false);
    assert_eq!(files.len(), 1, "{said}");
    assert_eq!(files["set 1/C/a/b/one.bin"], data, "{said}");
    let (files, said) = extract(&[&one], false);
    assert_eq!(files["set 1/C/a/b/one.bin"], data[..done], "{said}");
    assert!(said.contains("the end is missing"), "{said}");
}

#[test]
fn mtf_blocks_without_streams() {
    // Some programs give no offset for the first stream if there is none.
    let bare = |id: &[u8; 4], at: usize, name: &str| {
        let mut b = mtf_block(id, false, at, name, 0);
        b[8..10].fill(0);
        if id == b"TAPE" {
            b[84..86].copy_from_slice(&256u16.to_le_bytes());
        }
        mtf_sum(&mut b, 50);
        b.resize(256, 0);
        b
    };
    let t = [
        bare(b"TAPE", 0, ""),
        bare(b"SSET", 0, ""),
        bare(b"VOLB", 56, "C:"),
        bare(b"DIRB", 80, "a\0"),
        mtf_whole(
            mtf_block(b"FILE", false, 84, "f", 1),
            &[mtf_stream(b"STAN", 0, 2, b"hi")],
        ),
    ]
    .concat();
    let (files, said) = extract(&[&t], false);
    assert_eq!(files["set 1/C/a/f"], b"hi", "{said}");
    assert!(!said.contains("damage"), "{said}");
}

#[test]
fn unknown_data_is_kept_and_copies_are_exact() {
    let d = tap(&[Some(b"mystery"), Some(b" data"), None, Some(b"more"), None]);
    let (files, _) = extract(&[&d], false);
    assert_eq!(files["tape file 1.bin"], b"mystery data");
    assert_eq!(files["tape file 2.bin"], b"more");

    let mut bad = d.clone();
    bad.extend([0, 0, 0, 0x80, 0, 0, 0, 0x80, 0xff, 0xff, 0xff, 0xff]);
    let (dir, mut r) = reel("a.tap", &bad);
    let to = dir.path().join("copy.tap");
    let c = copy(r.as_mut(), &to, &mut |_, _| {}).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), bad);
    assert_eq!(c.unreadable, [(0, 5)]);
    assert!(dir.path().join("copy.tap.map.json").exists());
    assert!(copy(r.as_mut(), &to, &mut |_, _| {}).is_err());
}

#[test]
fn dates() {
    assert_eq!(epoch(1970, 1, 1, 0, 0, 0), Some(0));
    assert_eq!(epoch(2024, 2, 29, 12, 0, 1), Some(1_709_208_001));
    assert_eq!(epoch(2024, 13, 1, 0, 0, 0), None);
}
