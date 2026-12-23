//! LTFS, the file system for LTO tapes (ISO/IEC 20919). The tape has two
//! partitions. The index, an XML file, is written again after changes and the
//! old ones stay, so they still know files that were deleted later.

use crate::xml::{Event, Xml};
use crate::{epoch, Entry, Kind, Object, Options, Reel, Sink, MAX_BLOCK};
use anyhow::Result;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

/// The largest index accepted.
const INDEX: usize = 1 << 30;
const DEPTH: usize = 1024;
const LARGEST: u64 = 1 << 44;

/// One partition of a volume, and where to find it.
struct Part {
    reel: usize,
    partition: u32,
    /// The letter other parts of the volume use for it.
    letter: String,
    volume: String,
    block_size: u64,
}

struct Extent {
    /// Place in the file.
    at: u64,
    letter: String,
    block: u64,
    skip: u64,
    len: u64,
}

#[derive(Default)]
struct File {
    parent: usize,
    name: String,
    size: u64,
    modified: Option<i64>,
    link: Option<String>,
    extents: Vec<Extent>,
}

#[derive(Default)]
struct Index {
    generation: u64,
    /// Parent, name and date. The first is the root.
    folders: Vec<(usize, String, Option<i64>)>,
    files: Vec<File>,
    whole: bool,
}

/// Read all LTFS volumes. Gives the numbers of the reels that hold them.
pub fn read(
    reels: &mut [Box<dyn Reel>],
    opt: &Options,
    sink: &mut dyn Sink,
) -> Result<HashSet<usize>> {
    let mut parts = Vec::new();
    for (i, reel) in reels.iter_mut().enumerate() {
        for partition in 0..reel.partitions() {
            if let Some((letter, volume, block_size)) = label(reel.as_mut(), partition) {
                parts.push(Part {
                    reel: i,
                    partition,
                    letter,
                    volume,
                    block_size,
                });
            }
        }
    }
    let mut done = HashSet::new();
    let mut volumes: Vec<String> = parts.iter().map(|p| p.volume.clone()).collect();
    volumes.sort();
    volumes.dedup();
    let many = volumes.len() > 1;
    for (n, id) in volumes.iter().enumerate() {
        let mine: Vec<&Part> = parts.iter().filter(|p| p.volume == *id).collect();
        let folder = if many {
            format!("volume {}/", n + 1)
        } else {
            String::new()
        };
        if volume(reels, &mine, &folder, opt, sink)? {
            done.extend(mine.iter().map(|p| p.reel));
        } else {
            sink.note(
                "LTFS: no index could be read, so names are lost; saving the raw data".into(),
            );
        }
    }
    Ok(done)
}

/// Partition letter, volume and block size from the label of a partition.
fn label(reel: &mut dyn Reel, partition: u32) -> Option<(String, String, u64)> {
    reel.seek(partition, 0).ok()?;
    for _ in 0..4 {
        let (Object::Data(d) | Object::Bad(d)) = reel.read().ok()? else {
            continue;
        };
        if d.len() > 1 << 20 || !holds(&d, b"<ltfslabel") {
            continue;
        }
        let text = String::from_utf8_lossy(&d);
        let (mut letter, mut volume, mut size) = (String::new(), String::new(), 0u64);
        let mut path = Vec::new();
        for e in Xml::new(&text) {
            match e {
                Event::Open(n, _) => path.push(n.to_string()),
                Event::Close(_) => {
                    path.pop();
                }
                Event::Text(t) => {
                    let t = t.trim();
                    match path
                        .iter()
                        .rev()
                        .map(String::as_str)
                        .take(2)
                        .collect::<Vec<_>>()[..]
                    {
                        ["partition", "location"] => letter = t.into(),
                        ["volumeuuid", _] => volume = t.into(),
                        ["blocksize", _] => size = t.parse().unwrap_or(0),
                        _ => {}
                    }
                }
            }
        }
        return Some((letter, volume, size.min(MAX_BLOCK as u64)));
    }
    None
}

fn holds(d: &[u8], what: &[u8]) -> bool {
    let d = &d[..d.len().min(4096)];
    d.windows(what.len()).any(|w| w == what)
}

/// Read one volume; false if it has no index.
fn volume(
    reels: &mut [Box<dyn Reel>],
    parts: &[&Part],
    folder: &str,
    opt: &Options,
    sink: &mut dyn Sink,
) -> Result<bool> {
    // Every index follows a mark, so going from mark to mark finds them all.
    let mut found: Vec<(u64, &Part, u64)> = Vec::new();
    for &p in parts {
        let reel = &mut reels[p.reel];
        reel.seek(p.partition, 0)?;
        while found.len() < 1_000_000 {
            let block = reel.block();
            let mark = match reel.read()? {
                Object::Data(d) | Object::Bad(d) => {
                    if holds(&d, b"<ltfsindex") {
                        found.push((generation(&d), p, block));
                    }
                    false
                }
                Object::Mark => true,
                Object::End => break,
            };
            if !mark && !reel.to_mark()? {
                break;
            }
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.0));

    let mut seen: HashSet<u64> = HashSet::new();
    let mut any = false;
    let mut last = None;
    let (mut older, mut damaged) = (0u64, 0);
    let mut kept: Vec<Index> = Vec::new();
    for (g, p, block) in found {
        // The two partitions hold copies of the same index.
        if last == Some(g) {
            continue;
        }
        let i = load(reels[p.reel].as_mut(), p.partition, block)?;
        if !i.whole {
            damaged += 1;
            // Use what there is, once a good one is found.
            if kept.len() < 4 {
                kept.push(i);
            }
            continue;
        }
        last = Some(g);
        let live = !any;
        if live {
            any = true;
            sink.note(format!("LTFS: index {g} is the newest that is complete"));
        }
        older += files(reels, parts, folder, &i, live, opt, &mut seen, sink)?;
        for k in kept.drain(..) {
            older += files(reels, parts, folder, &k, false, opt, &mut seen, sink)?;
        }
    }
    let none = !any;
    for k in kept {
        older += files(reels, parts, folder, &k, none, opt, &mut seen, sink)?;
        any = true;
    }
    if damaged > 0 {
        sink.note(format!("LTFS: {damaged} index copies are damaged"));
    }
    if older > 0 && !opt.older {
        sink.note(format!(
            "LTFS: {older} deleted or older file(s) are known from earlier indexes; add --older to include them"
        ));
    }
    Ok(any)
}

/// The number of an index, from its first block.
fn generation(d: &[u8]) -> u64 {
    let text = String::from_utf8_lossy(&d[..d.len().min(1 << 16)]);
    let after = text.split_once("<generationnumber>").map_or("", |t| t.1);
    let digits = after.split('<').next().unwrap_or("");
    digits.trim().parse().unwrap_or(0)
}

fn load(reel: &mut dyn Reel, partition: u32, block: u64) -> Result<Index> {
    reel.seek(partition, block)?;
    let mut all = Vec::new();
    let mut whole = true;
    loop {
        match reel.read()? {
            Object::Data(d) => all.extend_from_slice(&d),
            Object::Bad(d) => {
                whole = false;
                all.extend_from_slice(&d);
            }
            Object::Mark | Object::End => break,
        }
        if all.len() > INDEX {
            whole = false;
            break;
        }
    }
    let text = match String::from_utf8(all) {
        Ok(t) => t,
        Err(e) => {
            whole = false;
            String::from_utf8_lossy(e.as_bytes()).into_owned()
        }
    };
    let mut i = parse(&text);
    i.whole &= whole;
    Ok(i)
}

/// `%41` is `A` where a name says it is encoded this way.
fn percent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |at: usize| b.get(at).and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Dates look like 2026-03-01T12:30:00.123456789Z.
fn date(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b).and_then(|p| p.parse::<i64>().ok());
    epoch(
        n(0, 4)?,
        n(5, 7)?,
        n(8, 10)?,
        n(11, 13)?,
        n(14, 16)?,
        n(17, 19)?,
    )
}

/// Everything up to the first damage.
fn parse(text: &str) -> Index {
    let mut index = Index::default();
    let mut path: Vec<&str> = Vec::new();
    let mut inside: Vec<usize> = Vec::new();
    let mut file: Option<File> = None;
    let mut extent: Option<Extent> = None;
    let mut value = String::new();
    let mut encoded = false;
    for e in Xml::new(text) {
        match e {
            Event::Open(name, attributes) => {
                if path.len() >= DEPTH {
                    return index;
                }
                path.push(name);
                value.clear();
                encoded = attributes.contains("percentencoded") && attributes.contains("true");
                match name {
                    "directory" => {
                        let parent = inside.last().copied().unwrap_or(0);
                        inside.push(index.folders.len());
                        index.folders.push((parent, String::new(), None));
                    }
                    "file" => {
                        file = Some(File {
                            parent: inside.last().copied().unwrap_or(0),
                            ..File::default()
                        });
                    }
                    "extent" => {
                        extent = Some(Extent {
                            at: 0,
                            letter: String::new(),
                            block: 0,
                            skip: 0,
                            len: 0,
                        });
                    }
                    _ => {}
                }
            }
            Event::Text(t) => value.push_str(&t),
            Event::Close(name) => {
                if path.pop() != Some(name) {
                    return index;
                }
                let v = std::mem::take(&mut value);
                let number = || v.trim().parse::<u64>().unwrap_or(0);
                let parent = path.last().copied().unwrap_or("");
                match (parent, name) {
                    ("ltfsindex", "generationnumber") => index.generation = number(),
                    ("", "ltfsindex") => index.whole = true,
                    ("directory", "name" | "modifytime") => {
                        if let Some(d) = inside.last().and_then(|i| index.folders.get_mut(*i)) {
                            match name {
                                "name" if encoded => d.1 = percent(&v),
                                "name" => d.1 = v,
                                _ => d.2 = date(v.trim()),
                            }
                        }
                    }
                    ("file", _) => {
                        let Some(f) = &mut file else { continue };
                        match name {
                            "name" if encoded => f.name = percent(&v),
                            "name" => f.name = v,
                            "length" => f.size = number(),
                            "modifytime" => f.modified = date(v.trim()),
                            "symlink" => f.link = Some(v),
                            _ => {}
                        }
                    }
                    ("extent", _) => {
                        let Some(x) = &mut extent else { continue };
                        match name {
                            "fileoffset" => x.at = number(),
                            "partition" => x.letter = v.trim().into(),
                            "startblock" => x.block = number(),
                            "byteoffset" => x.skip = number(),
                            "bytecount" => x.len = number(),
                            _ => {}
                        }
                    }
                    (_, "extent") => {
                        if let (Some(f), Some(x)) = (&mut file, extent.take()) {
                            f.extents.push(x);
                        }
                    }
                    (_, "file") => index.files.extend(file.take()),
                    (_, "directory") => {
                        inside.pop();
                    }
                    _ => {}
                }
            }
        }
    }
    index
}

impl Index {
    fn folder(&self, mut i: usize) -> String {
        let mut names = Vec::new();
        // The root carries the name of the volume.
        while i > 0 {
            let Some((parent, name, _)) = self.folders.get(i) else {
                break;
            };
            names.push(name.as_str());
            i = *parent;
        }
        names.reverse();
        names.join("/")
    }
}

fn place(f: &File) -> Option<(&str, u64)> {
    f.extents.first().map(|x| (x.letter.as_str(), x.block))
}

/// Files that are the same in two indexes have the same key.
fn key(f: &File, path: &str) -> u64 {
    let mut h = DefaultHasher::new();
    f.size.hash(&mut h);
    if f.extents.is_empty() {
        path.hash(&mut h);
        f.link.hash(&mut h);
    }
    for x in &f.extents {
        (x.at, &x.letter, x.block, x.skip, x.len).hash(&mut h);
    }
    h.finish()
}

/// Hand over the files of an index. Of an older one, only those not seen in
/// a newer one; gives their number.
#[allow(clippy::too_many_arguments)]
fn files(
    reels: &mut [Box<dyn Reel>],
    parts: &[&Part],
    folder: &str,
    index: &Index,
    live: bool,
    opt: &Options,
    seen: &mut HashSet<u64>,
    sink: &mut dyn Sink,
) -> Result<u64> {
    let join = |a: String, b: &str| match a.is_empty() {
        true => format!("{folder}{b}"),
        false => format!("{folder}{a}/{b}"),
    };
    if live {
        for (i, f) in index.folders.iter().enumerate().skip(1) {
            sink.start(&Entry {
                path: format!("{folder}{}", index.folder(i)),
                kind: Kind::Folder,
                size: 0,
                modified: f.2,
                link: None,
                format: "ltfs",
                older: None,
            })?;
            sink.finish(None, None)?;
        }
    }
    let mut n = 0;
    // In the order of the tape, so that a drive need not go back and forth.
    let mut order: Vec<&File> = index.files.iter().collect();
    order.sort_by(|a, b| place(a).cmp(&place(b)));
    for f in order {
        let path = join(index.folder(f.parent), &f.name);
        let new = seen.insert(key(f, &path));
        if !live {
            if !new {
                continue;
            }
            n += 1;
            if !opt.older {
                continue;
            }
        }
        let is_link = f.link.is_some();
        let want = sink.start(&Entry {
            path,
            kind: if is_link { Kind::Symlink } else { Kind::File },
            size: f.size,
            modified: f.modified,
            link: f.link.clone(),
            format: "ltfs",
            older: (!live).then_some(index.generation),
        })?;
        if !want || is_link {
            sink.finish(None, None)?;
            continue;
        }
        let mut problem = None;
        for x in &f.extents {
            if let Some(p) = extent(reels, parts, x, sink)? {
                problem = Some(p);
            }
        }
        if f.size > LARGEST {
            problem = Some("damaged: impossible size");
        }
        sink.finish(Some(f.size).filter(|n| *n <= LARGEST), problem)?;
    }
    Ok(n)
}

/// Copy one piece of a file; says what went wrong, if anything.
fn extent(
    reels: &mut [Box<dyn Reel>],
    parts: &[&Part],
    x: &Extent,
    sink: &mut dyn Sink,
) -> Result<Option<&'static str>> {
    let Some(p) = parts.iter().find(|p| p.letter == x.letter) else {
        return Ok(Some("part of it is on a partition that is missing"));
    };
    if x.at.saturating_add(x.len) > LARGEST || x.skip > MAX_BLOCK as u64 {
        return Ok(Some("damaged: impossible size"));
    }
    let reel = &mut reels[p.reel];
    if reel.seek(p.partition, x.block).is_err() {
        return Ok(Some("part of it could not be reached"));
    }
    let (mut skip, mut done, mut problem) = (x.skip, 0, None);
    while done < x.len {
        let (d, lost) = match reel.read()? {
            Object::Data(d) => (d, 0),
            Object::Bad(d) => {
                problem = Some("damaged: unreadable parts were filled with zeros");
                let lost = if d.is_empty() { p.block_size } else { 0 };
                (d, lost)
            }
            Object::Mark | Object::End => return Ok(Some("the end is missing")),
        };
        // A lost block still takes up its place in the file.
        let len = d.len() as u64 + lost;
        let from = skip.min(len);
        skip -= from;
        let n = (len - from).min(x.len - done);
        if let Some(b) = d.get(from as usize..(from + n) as usize) {
            sink.write(x.at + done, b)?;
        }
        done += n;
    }
    Ok(problem)
}
