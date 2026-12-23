//! The ReFS log. Windows writes every change to it before the change itself:
//! a new record, the blocks a file gets, the contents of tiny files, and the
//! removal. Playing it back gives deleted files as they were just before they
//! were deleted, even when no page lists them any more.

use super::{item, u16_, u32_, u64_, File, Item, Run, Vol, ROOT};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Log pages hold their own size; this is the usual and smallest one.
pub(super) const PAGE: usize = 4096;
/// Contents kept in a record are far smaller than this.
const RESIDENT: usize = 1 << 20;
/// Kinds of attribute: contents in the record, and in blocks.
const INSIDE: usize = 0x8000_0001;
const OUTSIDE: usize = 0x8000_0002;
/// In a list of blocks: space is promised, but no blocks are chosen yet.
pub(super) const PROMISED: usize = 0x20;

/// Place in the order of the log, when a page of it starts here.
pub(super) fn sequence(b: &[u8]) -> Option<u64> {
    (b.starts_with(b"MLog") && u64_(b, 0x78) != 0).then(|| u64_(b, 0x78))
}

struct Record<'b> {
    op: usize,
    /// Which table, then which rows inside rows, the change is made in.
    path: Vec<&'b [u8]>,
    values: Vec<&'b [u8]>,
}

impl<'b> Record<'b> {
    fn value(&self, i: usize) -> &'b [u8] {
        self.values.get(i).copied().unwrap_or_default()
    }
}

/// The changes in one page. They come in groups; a change without a place of
/// its own belongs to the place of the one before it.
fn records(b: &[u8]) -> Vec<Record<'_>> {
    let mut out: Vec<Record> = Vec::new();
    let mut group = 0x78 + u32_(b, 0xA0).min(b.len());
    while group + 8 <= b.len() && u32_(b, group) > 0 && u32_(b, group + 4) == 8 {
        let end = (group + 8 + u32_(b, group)).min(b.len());
        let mut at = group + 8;
        while at + 0x28 <= end {
            let size = u32_(b, at);
            if size < 0x28 || at + size > end {
                break;
            }
            let r = &b[at..at + size];
            let list = |count: usize, from: usize| -> Vec<&[u8]> {
                (0..u32_(r, count).min(8))
                    .map(|i| {
                        let e = u32_(r, from).saturating_add(i * 8);
                        if e >= r.len() {
                            return Default::default();
                        }
                        let (o, n) = (u32_(r, e), u32_(r, e + 4));
                        r.get(o..o.saturating_add(n)).unwrap_or_default()
                    })
                    .collect()
            };
            let mut path = list(8, 12);
            if path.is_empty() {
                path = out.last().map(|r| r.path.clone()).unwrap_or_default();
            }
            out.push(Record {
                op: u32_(r, 4),
                path,
                values: list(16, 20),
            });
            at += size;
        }
        group = end;
    }
    out
}

fn blocks_row(key: &[u8]) -> bool {
    u16_(key, 12) == 0x80
}

/// A file as far as the log has told.
#[derive(Default)]
struct State {
    /// Dates, attributes and size, at their places in the record.
    head: Vec<u8>,
    inside: Option<Vec<u8>>,
    /// First block in the file: address and count.
    runs: BTreeMap<u64, (u64, u64)>,
    /// Blocks and contents given up. When a file is deleted this is the first
    /// step, so it only counts once the file gets new blocks.
    freed: Vec<(u64, u64)>,
    inside_freed: bool,
    valid: u64,
    /// Its whole life is known, not only the last part.
    whole: bool,
}

impl State {
    fn new(whole: bool) -> State {
        State {
            head: vec![0; 0xA8],
            valid: u64::MAX,
            whole,
            ..State::default()
        }
    }

    fn from_row(vol: &Vol, row: &[u8]) -> State {
        let f = vol.file(row);
        let mut s = State::new(true);
        let n = row.len().min(s.head.len());
        s.head[..n].copy_from_slice(&row[..n]);
        s.inside = f.resident;
        s.valid = f.valid;
        for r in f.runs {
            s.runs.insert(r.vcn, (r.address, r.count));
        }
        s
    }

    fn cut(&mut self, from: u64, count: u64) {
        let to = from.saturating_add(count);
        let first = self
            .runs
            .range(..from)
            .next_back()
            .map_or(from, |(&v, _)| v);
        let hit: Vec<_> = self
            .runs
            .range(first..to.max(first))
            .map(|(&v, &r)| (v, r))
            .collect();
        for (v, (address, n)) in hit {
            let end = v.saturating_add(n);
            if end <= from {
                continue;
            }
            self.runs.remove(&v);
            if v < from {
                self.runs.insert(v, (address, from - v));
            }
            if end > to {
                self.runs
                    .insert(to, (address.saturating_add(to - v), end - to));
            }
        }
    }

    /// The same file under another name, or not?
    fn identity(&self) -> (u64, u64) {
        (u64_(&self.head, 0x28), u64_(&self.head, 0x80))
    }

    fn apply(&mut self, vol: &Vol, r: &Record) {
        let kind = u32_(r.value(0), 8);
        let blocks = r.path.len() == 3 && u16_(r.path[2], 16) == 0x80;
        match (r.op, r.path.len()) {
            (1, 2) if kind == INSIDE && blocks_row(r.value(0)) => {
                self.set_inside(0, r.value(1), true);
            }
            (1, 2) if kind == OUTSIDE && blocks_row(r.value(0)) && r.value(1).len() > 0x88 => {
                let mut runs = Vec::new();
                vol.runs(
                    r.value(1),
                    u32_(r.value(1), 0),
                    0,
                    &mut runs,
                    &mut HashSet::new(),
                );
                for r in runs {
                    self.cut(r.vcn, r.count);
                    self.runs.insert(r.vcn, (r.address, r.count));
                }
            }
            (2, 2) if kind == INSIDE => self.inside_freed = true,
            (3, 2) if kind == INSIDE => self.set_inside(u32_(r.value(2), 0), r.value(1), false),
            (4, 2) if (0x38..=0x80).contains(&r.value(0).len()) => {
                let v = r.value(0);
                self.head[0x28..0x28 + v.len()].copy_from_slice(v);
            }
            (6, _) if blocks => {
                for (from, count) in std::mem::take(&mut self.freed) {
                    self.cut(from, count);
                }
                if std::mem::take(&mut self.inside_freed) {
                    self.inside = None;
                }
                let (address, count) = (u64_(r.value(0), 0), u32_(r.value(0), 8) as u64);
                let vcn = u64_(r.value(2), 0);
                if count == 0 || count > vol.per || vcn >= 1 << 47 {
                    return;
                }
                self.cut(vcn, count);
                let promised = u32_(r.value(1), 0) & PROMISED != 0;
                let address = if promised { u64::MAX } else { address };
                self.runs.insert(vcn, (address, count));
                self.valid = u64::MAX;
            }
            (7, _) if blocks => self.freed.push((u64_(r.value(0), 0), u64_(r.value(0), 8))),
            _ => {}
        }
    }

    /// Part of the contents row. The row starts with the place of the data.
    fn set_inside(&mut self, at: usize, data: &[u8], all: bool) {
        if at.saturating_add(data.len()) > RESIDENT {
            return;
        }
        let row = self.inside.get_or_insert_default();
        if all {
            row.clear();
        }
        // Kept without the 0x3C bytes in front, as they are always the same.
        const FRONT: usize = 0x3C;
        let skip = FRONT.saturating_sub(at).min(data.len());
        let (at, data) = (at.max(FRONT) - FRONT, &data[skip..]);
        if data.is_empty() {
            return;
        }
        if row.len() < at + data.len() {
            row.resize(at + data.len(), 0);
        }
        row[at..at + data.len()].copy_from_slice(data);
    }

    fn finish(self, vol: &Vol) -> Option<File> {
        let mut f = vol.head(&self.head);
        if f.created == 0 {
            return None;
        }
        f.valid = self.valid;
        if let Some(mut r) = self.inside {
            if (r.len() as u64) < f.size {
                return None;
            }
            r.truncate(f.size as usize);
            f.resident = Some(r);
        } else {
            // Without its beginning, a hole may as well be a missing part.
            let mut next = 0;
            for (&vcn, &(address, count)) in &self.runs {
                if vcn > next && !self.whole && next.saturating_mul(vol.cluster) < f.size {
                    return None;
                }
                next = vcn.saturating_add(count);
                f.runs.push(Run {
                    address,
                    vcn,
                    count,
                });
            }
            if !self.whole && next.saturating_mul(vol.cluster) < f.size {
                return None;
            }
        }
        f.found = f.resident.is_some() || !f.runs.is_empty();
        Some(f)
    }
}

/// Written at about the same time. The upper half of the order counts
/// something else.
fn near(a: u64, b: u64) -> bool {
    (a as u32).wrapping_sub(b as u32) <= 2
}

/// Folder, name, and the file as it was.
pub(super) type Gone = (u64, String, File);
/// Number of a folder, the folder it is in, and its name.
pub(super) type Folder = (u64, u64, String);

/// Plays the log back. `pages` are the places of its pages with their order.
pub(super) fn replay(
    vol: &Vol,
    mut pages: Vec<(u64, u64)>,
    cancelled: &dyn Fn() -> bool,
) -> (Vec<Gone>, Vec<Folder>) {
    type Key = (u64, Vec<u8>);
    pages.sort_unstable();
    let mut files: HashMap<Key, State> = HashMap::new();
    let mut gone: Vec<(u64, u64, String, State)> = Vec::new();
    let mut folders = Vec::new();
    // Records made lately: a rename makes the new one and removes the old one.
    let mut made: Vec<(u64, (u64, u64), Key)> = Vec::new();
    for (order, at) in pages {
        if cancelled() {
            break;
        }
        let Ok(head) = vol.src.read_full(at, PAGE) else {
            continue;
        };
        let size = match u32_(&head, 12) {
            n if n > PAGE && n <= 65536 && n.is_power_of_two() => n,
            _ => PAGE,
        };
        let page = match size {
            PAGE => head,
            _ => vol.src.read_full(at, size).unwrap_or(head),
        };
        made.retain(|m| near(order, m.0));
        for r in records(&page) {
            let Some(table) = r.path.first().filter(|k| k.len() >= 28) else {
                continue;
            };
            let dir = u64_(table, 20);
            if dir < ROOT {
                continue;
            }
            if r.path.len() > 1 {
                let row = r.path[1].get(12..).unwrap_or_default();
                if !row.starts_with(&[0x30, 0, 1, 0]) {
                    continue;
                }
                let key = (dir, row.to_vec());
                if r.op == 0 && r.path.len() == 2 {
                    files.insert(key, State::new(true));
                } else {
                    files
                        .entry(key)
                        .or_insert_with(|| State::new(false))
                        .apply(vol, &r);
                }
                continue;
            }
            let row = r.value(0);
            match r.op {
                1 => match item(row, r.value(1)) {
                    Some(Item::File(_)) => {
                        let s = State::from_row(vol, r.value(1));
                        let who = s.identity();
                        let late = gone.iter().rev().take_while(|g| near(order, g.0));
                        if let Some(i) = late.enumerate().find(|g| g.1 .3.identity() == who) {
                            gone.remove(gone.len() - 1 - i.0);
                        }
                        let key = (dir, row.to_vec());
                        made.push((order, who, key.clone()));
                        files.insert(key, s);
                    }
                    Some(Item::Dir(name, id)) => folders.push((id, dir, name)),
                    None => {}
                },
                2 if row.starts_with(&[0x30, 0, 1, 0]) => {
                    let key = (dir, row.to_vec());
                    let Some(s) = files.remove(&key) else {
                        continue;
                    };
                    let who = s.identity();
                    let moved = made.iter().any(|m| m.1 == who && m.2 != key);
                    if let (false, Some(name)) = (moved, super::name_of(row)) {
                        gone.push((order, dir, name, s));
                    }
                }
                _ => {}
            }
        }
    }
    let gone = gone
        .into_iter()
        .filter_map(|(_, dir, name, s)| Some((dir, name, s.finish(vol)?)))
        .collect();
    (gone, folders)
}
