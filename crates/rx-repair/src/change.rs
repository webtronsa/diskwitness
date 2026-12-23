//! Carries out changes to a disk's layout so that they survive being cut off
//! at any moment.
//!
//! A [`Change`] is a list of stages: sector writes, and at most one copy of a
//! whole partition to another place. The journal is written to another drive
//! first. It holds the whole change, then gains one line for each finished
//! piece. Every line reaches the journal's drive before the next piece starts,
//! and every piece reaches the disk before its line is written. So whatever
//! happens, `stage` and `done` describe the disk:
//!
//! - stages before `stage` are complete, those after it untouched;
//! - of a copy, the first `done` pieces are intact at the new place and all
//!   others at the old place. Pieces are never longer than the distance moved
//!   and are copied from the end that faces the new place, so a write only
//!   ever covers pieces that are already safe.
//!
//! This holds in both directions, so an interrupted change can be finished
//! ([`resume`]) or taken back ([`undo`]), also if that is itself cut off.

use crate::{now_unix, volume, Target};
use anyhow::{bail, ensure, Context, Result};
use rx_media::{BlockSource, MediaError, SECTOR};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

pub const FORMAT: &str = "diskwitness-partition-journal/1";
/// The largest piece copied at once.
pub(crate) const PIECE: u64 = 32 << 20;

/// Gets the bytes copied so far and the total.
pub type Progress<'a> = &'a mut dyn FnMut(u64, u64);

/// A write of whole sectors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    pub offset: u64,
    pub what: String,
    #[serde(with = "as_hex")]
    pub old: Vec<u8>,
    #[serde(with = "as_hex")]
    pub new: Vec<u8>,
}

impl From<crate::Write> for Patch {
    fn from(w: crate::Write) -> Self {
        Self {
            offset: w.offset,
            what: w.what,
            old: w.old,
            new: w.new,
        }
    }
}

mod as_hex {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(b))
    }
    pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Vec<u8>, D::Error> {
        hex::decode(String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

/// Copy `len` bytes to another place, which may overlap the old one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Move {
    pub from: u64,
    pub to: u64,
    pub len: u64,
    pub piece: u64,
}

impl Move {
    pub(crate) fn new(from: u64, to: u64, len: u64) -> Self {
        let piece = from.abs_diff(to).min(PIECE);
        Self {
            from,
            to,
            len,
            piece,
        }
    }
    pub fn overlaps(&self) -> bool {
        self.from.abs_diff(self.to) < self.len
    }
    fn count(&self) -> u64 {
        self.len.div_ceil(self.piece)
    }
    /// Position in the partition and length of piece `i`, in copying order.
    fn piece(&self, i: u64) -> (u64, usize) {
        let before = i * self.piece;
        let n = self.piece.min(self.len - before);
        if self.to < self.from {
            (before, n as usize)
        } else {
            (self.len - before - n, n as usize)
        }
    }
    fn covers(&self, offset: u64) -> bool {
        (self.to..self.to + self.len).contains(&offset)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Write(Vec<Patch>),
    Copy(Move),
}

impl Stage {
    fn full(&self) -> u64 {
        match self {
            Stage::Write(_) => 0,
            Stage::Copy(m) => m.count(),
        }
    }
}

/// The volume in a partition that changes size must fit before and after.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fit {
    pub at: u64,
    pub old_len: u64,
    pub new_len: u64,
}

/// A change to a disk's layout, ready to be shown and carried out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    /// Short name, used for the journal file.
    pub id: String,
    pub title: String,
    /// What will happen, in plain language.
    pub steps: Vec<String>,
    pub warnings: Vec<String>,
    pub disk_size: u64,
    pub stages: Vec<Stage>,
    pub fit: Option<Fit>,
}

impl Change {
    fn copy(&self) -> Option<(usize, &Move)> {
        self.stages.iter().enumerate().find_map(|(i, s)| match s {
            Stage::Copy(m) => Some((i, m)),
            Stage::Write(_) => None,
        })
    }

    /// Everything the engine relies on; journals are read from files.
    fn validate(&self) -> Result<()> {
        let whole = |n: u64| n > 0 && n.is_multiple_of(SECTOR);
        let inside = |at: u64, len: u64| {
            at.is_multiple_of(SECTOR) && at.checked_add(len).is_some_and(|e| e <= self.disk_size)
        };
        let mut copies = 0;
        for s in &self.stages {
            let ok = match s {
                Stage::Write(ps) => ps.iter().all(|p| {
                    p.old.len() == p.new.len()
                        && whole(p.new.len() as u64)
                        && inside(p.offset, p.new.len() as u64)
                }),
                Stage::Copy(m) => {
                    copies += 1;
                    whole(m.len)
                        && whole(m.piece)
                        && m.piece <= PIECE
                        && m.piece <= m.from.abs_diff(m.to)
                        && inside(m.from, m.len)
                        && inside(m.to, m.len)
                }
            };
            ensure!(ok && copies <= 1, "the journal is damaged");
        }
        ensure!(!self.stages.is_empty(), "the journal is damaged");
        Ok(())
    }
}

// ------------------------------------------------------------ journal

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Header {
    pub format: String,
    pub tool_version: String,
    pub created_unix: u64,
    pub target: String,
    pub change: Change,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Line {
    stage: usize,
    done: u64,
    /// SHA-256 of the piece just copied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sum: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    undone: bool,
}

/// Where journal lines go. Returns once they are safely stored.
trait Store: Send {
    fn put(&mut self, at: u64, bytes: &[u8]) -> Result<()>;
}

impl Store for File {
    fn put(&mut self, at: u64, bytes: &[u8]) -> Result<()> {
        // Also drops what a failed earlier attempt left behind.
        self.set_len(at)?;
        self.seek(SeekFrom::Start(at))?;
        self.write_all(bytes)?;
        self.sync_all()?;
        Ok(())
    }
}

/// An open journal.
pub struct Log {
    store: Box<dyn Store>,
    end: u64,
    pub head: Header,
    at: Line,
    sums: HashMap<u64, String>,
}

fn line(json: &str) -> String {
    format!("{:08x} {json}\n", crc32fast::hash(json.as_bytes()))
}

/// The next complete, undamaged line.
fn next_line<'a>(b: &mut &'a [u8]) -> Option<&'a [u8]> {
    let all: &'a [u8] = b;
    let n = all.iter().position(|&c| c == b'\n')?;
    let (l, rest) = (&all[..n], &all[n + 1..]);
    let (crc, json) = (l.get(..8)?, l.get(9..)?);
    if format!("{:08x}", crc32fast::hash(json)).as_bytes() != crc {
        return None;
    }
    *b = rest;
    Some(json)
}

impl Log {
    /// Read a journal. A last line that was cut off counts as not written.
    fn parse(bytes: &[u8], store: Box<dyn Store>) -> Result<Self> {
        let mut rest = bytes;
        let head: Header = next_line(&mut rest)
            .and_then(|l| serde_json::from_slice(l).ok())
            .context("this is not a complete partition journal. If the change was cut off right at its start, nothing on the disk was changed")?;
        ensure!(
            head.format == FORMAT,
            "unsupported journal format {}",
            head.format
        );
        head.change.validate()?;
        let mut log = Self {
            store,
            end: 0,
            head,
            at: Line::default(),
            sums: HashMap::new(),
        };
        while let Some(l) = next_line(&mut rest) {
            let l: Line = serde_json::from_slice(l).context("the journal is damaged")?;
            log.enter(l)?;
        }
        // Only the very last line can have been cut off.
        let more = rest.iter().position(|&c| c == b'\n');
        ensure!(
            more.is_none_or(|n| n + 1 == rest.len()),
            "the journal is damaged"
        );
        log.end = (bytes.len() - rest.len()) as u64;
        Ok(log)
    }

    fn enter(&mut self, l: Line) -> Result<()> {
        let stages = &self.head.change.stages;
        let most = stages.get(l.stage).map_or(0, Stage::full);
        ensure!(
            l.stage <= stages.len() && l.done <= most,
            "the journal is damaged"
        );
        if let (Some(s), Some(i)) = (&l.sum, l.done.checked_sub(1)) {
            self.sums.insert(i, s.clone());
        }
        self.at = l;
        Ok(())
    }

    fn record(&mut self, l: Line) -> Result<()> {
        let text = line(&serde_json::to_string(&l)?);
        self.store
            .put(self.end, text.as_bytes())
            .context("writing the journal")?;
        self.end += text.len() as u64;
        self.enter(l)
    }

    fn reach(&mut self, stage: usize, done: u64) -> Result<()> {
        self.record(Line {
            stage,
            done,
            ..Line::default()
        })
    }

    fn create(dir: &Path, head: Header) -> Result<(PathBuf, Self)> {
        let first = line(&serde_json::to_string(&head)?);
        let name = format!("diskwitness-{}-{}", head.change.id, head.created_unix);
        // Never write over another journal.
        let (path, mut file) = (0..1000)
            .find_map(|i| {
                let path = dir.join(if i == 0 {
                    format!("{name}.journal")
                } else {
                    format!("{name}-{i}.journal")
                });
                match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&path)
                {
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                    r => Some(r.map(|f| (path, f))),
                }
            })
            .context("too many journals in this folder")?
            .with_context(|| format!("creating a journal in {}", dir.display()))?;
        let _ = file.try_lock();
        file.put(0, first.as_bytes())?;
        // The file's name must survive a power cut too.
        #[cfg(unix)]
        for d in [Some(dir), dir.parent()].into_iter().flatten() {
            if let Ok(d) = File::open(d) {
                let _ = d.sync_all();
            }
        }
        let log = Self::parse(first.as_bytes(), Box::new(file))?;
        Ok((path, log))
    }

    pub fn open(path: &Path) -> Result<Self> {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        if f.try_lock().is_err() {
            bail!("this journal is being used by another program");
        }
        let mut b = Vec::new();
        f.read_to_end(&mut b)?;
        // Lines left by a program that was stopped may not be stored yet.
        f.sync_all()?;
        Self::parse(&b, Box::new(f))
    }

    pub fn state(&self) -> &'static str {
        if self.at.undone {
            "undone"
        } else if self.at.stage == self.head.change.stages.len() {
            "complete"
        } else {
            "interrupted"
        }
    }
}

/// Is this a journal of a partition change, not of a repair?
pub fn is_journal(path: &Path) -> bool {
    let mut b = Vec::new();
    File::open(path).is_ok_and(|f| f.take(200).read_to_end(&mut b).is_ok())
        && String::from_utf8_lossy(&b).contains(FORMAT)
}

// ------------------------------------------------------------ engine

/// What the engine needs of a disk.
pub(crate) trait Disk: Send + Sync {
    fn size(&self) -> u64;
    fn read(&self, at: u64, len: usize) -> Result<Vec<u8>>;
    fn write(&self, at: u64, data: &[u8]) -> Result<()>;
    /// Returns once everything written is safely stored.
    fn sync(&self) -> Result<()>;
    /// Make the next read come from the disk itself.
    fn forget(&self) {}
}

impl Disk for Target {
    fn size(&self) -> u64 {
        Target::size(self)
    }
    fn read(&self, at: u64, len: usize) -> Result<Vec<u8>> {
        Target::read(self, at, len)
    }
    fn write(&self, at: u64, data: &[u8]) -> Result<()> {
        Target::write(self, at, data)
    }
    fn sync(&self) -> Result<()> {
        Target::sync(self)
    }
    fn forget(&self) {
        Target::forget(self)
    }
}

/// Lets the read-only code look at a disk that is open for changing.
pub(crate) struct View<'a>(pub &'a dyn Disk);

impl BlockSource for View<'_> {
    fn size(&self) -> u64 {
        self.0.size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> rx_media::Result<()> {
        let end = offset.checked_add(buf.len() as u64);
        let Some(end) = end.filter(|&e| e <= self.size()) else {
            return Err(MediaError::OutOfRange {
                offset,
                len: buf.len(),
                size: self.size(),
            });
        };
        // Drives only read whole sectors.
        let start = offset / SECTOR * SECTOR;
        let stop = end.next_multiple_of(SECTOR).min(self.size());
        let b = self
            .0
            .read(start, (stop - start) as usize)
            .map_err(|e| MediaError::Io {
                offset,
                source: std::io::Error::other(e),
            })?;
        let o = (offset - start) as usize;
        buf.copy_from_slice(&b[o..o + buf.len()]);
        Ok(())
    }
    fn describe(&self) -> String {
        "disk".into()
    }
}

fn sectors(b: &[u8]) -> std::slice::Chunks<'_, u8> {
    b.chunks(SECTOR as usize)
}

/// Write, wait until it is stored, and read it back.
fn store(disk: &dyn Disk, at: u64, data: &[u8]) -> Result<()> {
    disk.write(at, data)?;
    disk.sync()?;
    disk.forget();
    ensure!(
        disk.read(at, data.len())? == data,
        "what was written at {at} did not read back the same; the drive may be failing"
    );
    Ok(())
}

/// Turn `old` into `new`, also when an earlier attempt got partway.
fn put(disk: &dyn Disk, p: &Patch, old: &[u8], new: &[u8]) -> Result<()> {
    let now = disk.read(p.offset, new.len())?;
    let known = sectors(&now)
        .zip(sectors(old).zip(sectors(new)))
        .all(|(n, (a, b))| n == a || n == b);
    ensure!(known, "{} was changed by something else", p.what);
    if now != new {
        store(disk, p.offset, new).with_context(|| p.what.clone())?;
    }
    Ok(())
}

fn sum(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn forward(disk: &dyn Disk, log: &mut Log, say: Progress) -> Result<()> {
    // What a stopped program wrote may not have reached the disk yet.
    disk.sync()?;
    let stages = log.head.change.stages.clone();
    while let Some(stage) = stages.get(log.at.stage) {
        let s = log.at.stage;
        match stage {
            Stage::Write(ps) => {
                for p in ps {
                    put(disk, p, &p.old, &p.new)?;
                }
            }
            Stage::Copy(m) => {
                for i in log.at.done..m.count() {
                    let (p, n) = m.piece(i);
                    let data = disk.read(m.from + p, n)?;
                    store(disk, m.to + p, &data)?;
                    log.record(Line {
                        stage: s,
                        done: i + 1,
                        sum: Some(sum(&data)),
                        undone: false,
                    })?;
                    say(((i + 1) * m.piece).min(m.len), m.len);
                }
            }
        }
        log.reach(s + 1, 0)?;
    }
    Ok(())
}

fn backward(disk: &dyn Disk, log: &mut Log, say: Progress) -> Result<()> {
    disk.sync()?;
    let stages = log.head.change.stages.clone();
    if log.at.stage == stages.len() {
        let last = stages.len() - 1;
        log.reach(last, stages[last].full())?;
    }
    loop {
        let s = log.at.stage;
        match &stages[s] {
            Stage::Write(ps) => {
                for p in ps.iter().rev() {
                    put(disk, p, &p.new, &p.old)?;
                }
            }
            // Without an overlap the old place was never written to.
            Stage::Copy(m) if m.overlaps() => {
                for i in (0..log.at.done).rev() {
                    let (p, n) = m.piece(i);
                    let data = disk.read(m.to + p, n)?;
                    ensure!(
                        log.sums.get(&i) == Some(&sum(&data)),
                        "the partition's contents changed since they were copied"
                    );
                    store(disk, m.from + p, &data)?;
                    log.reach(s, i)?;
                    say(m.len - (i * m.piece).min(m.len), m.len);
                }
            }
            Stage::Copy(_) => {}
        }
        if s == 0 {
            return log.record(Line {
                undone: true,
                ..Line::default()
            });
        }
        log.reach(s - 1, stages[s - 1].full())?;
    }
}

/// Before writing anything: is this the right disk, in the state the journal
/// describes, and not used since?
fn check(disk: &dyn Disk, log: &Log, back: bool) -> Result<()> {
    let c = &log.head.change;
    ensure!(
        disk.size() == c.disk_size,
        "this disk has {} bytes but the change was made on one with {}; is this the right disk?",
        disk.size(),
        c.disk_size
    );
    let copy = c.copy();
    // What each sector outside the copied data may hold.
    let mut may: BTreeMap<u64, Vec<&[u8]>> = BTreeMap::new();
    for (i, s) in c.stages.iter().enumerate() {
        let Stage::Write(ps) = s else { continue };
        for p in ps {
            let pairs = sectors(&p.old).zip(sectors(&p.new));
            for (o, (old, new)) in (p.offset..).step_by(SECTOR as usize).zip(pairs) {
                if i < log.at.stage {
                    may.insert(o, vec![new]);
                } else if i == log.at.stage {
                    may.insert(o, vec![old, new]);
                } else if !copy.is_some_and(|(_, m)| m.covers(o)) {
                    may.entry(o).or_insert_with(|| vec![old]);
                }
            }
        }
    }
    for (o, may) in may {
        let now = disk.read(o, SECTOR as usize)?;
        ensure!(
            may.contains(&now.as_slice()),
            "sector {} is not as this change left it. Either this is another disk, or its partitions were changed or used since. Nothing was written",
            o / SECTOR
        );
    }
    if let Some(f) = &c.fit {
        let len = if back { f.old_len } else { f.new_len };
        let v = volume::check(&View(disk), f.at, len.max(f.old_len.max(f.new_len)))
            .context("checking the volume in the partition; nothing was written")?;
        ensure!(
            v.len <= len,
            "the volume was made bigger since and would no longer fit. Nothing was written"
        );
    }
    let Some((stage, m)) = copy else {
        return Ok(());
    };
    let later = log.at.stage > stage;
    let done = match later {
        true => m.count(),
        false if log.at.stage == stage => log.at.done,
        false => 0,
    };
    // Do the finished pieces still hold what was copied? Boot sectors that
    // were adjusted afterwards count as they were before.
    let adjusted: HashMap<u64, (&[u8], &[u8])> = c.stages[stage + 1..]
        .iter()
        .filter_map(|s| match s {
            Stage::Write(ps) => Some(ps),
            Stage::Copy(_) => None,
        })
        .flatten()
        .flat_map(|p| {
            (p.offset..)
                .step_by(SECTOR as usize)
                .zip(sectors(&p.new).zip(sectors(&p.old)))
        })
        .collect();
    let unchanged = |base: u64| -> Result<bool> {
        for i in 0..done {
            let (p, n) = m.piece(i);
            let mut b = disk.read(base + p, n)?;
            for (o, s) in (base + p..)
                .step_by(SECTOR as usize)
                .zip(b.chunks_mut(SECTOR as usize))
            {
                if let Some((new, old)) = adjusted.get(&o) {
                    if s == *new {
                        s.copy_from_slice(old);
                    }
                }
            }
            if log.sums.get(&i) != Some(&sum(&b)) {
                return Ok(false);
            }
        }
        Ok(true)
    };
    const USED: &str = "the partition was used or changed since it was copied, so this would lose data. Nothing was written";
    if back {
        // Before the copy is complete, a separate old place is still in use
        // and complete, and only the journal needs closing.
        if later || m.overlaps() {
            ensure!(
                unchanged(m.to)?,
                "the partition was used or changed since it was moved, so undo would lose data. To have it back at its old place, move it there. Nothing was written"
            );
        }
        if later && !m.overlaps() {
            // Is the old place the one in use? Then it needs no check.
            let mut old_in_use = true;
            for s in &c.stages[stage + 1..] {
                let Stage::Write(ps) = s else { continue };
                for p in ps.iter().filter(|p| !m.covers(p.offset)) {
                    old_in_use &= disk.read(p.offset, p.old.len())? == p.old;
                }
            }
            ensure!(
                old_in_use || unchanged(m.from)?,
                "the partition's old place was written to since, so it cannot simply be brought back. Move the partition again instead. Nothing was written"
            );
        }
    } else {
        if !later {
            ensure!(unchanged(m.to)?, USED);
        }
        if !m.overlaps() {
            ensure!(
                unchanged(m.from)?,
                "the partition was used after the move was interrupted. Nothing is lost: it is still complete at its old place. Undo this journal, then start the move again. Nothing was written"
            );
        }
    }
    Ok(())
}

// ------------------------------------------------------------ entry points

/// What a finished run has to say.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub journal: PathBuf,
    /// The system still uses the old table: restart before using the disk.
    pub restart: bool,
}

fn finish(t: &Target, journal: &Path) -> Outcome {
    Outcome {
        journal: journal.to_path_buf(),
        restart: !t.reread_table(),
    }
}

/// Carry out a change that was shown to the user. `replan` works it out again
/// on the locked disk; the result must be the same.
pub(crate) fn apply(
    target: &str,
    shown: &Change,
    journal_dir: &Path,
    replan: &dyn Fn(&dyn BlockSource) -> Result<Change>,
    say: Progress,
) -> Result<Outcome> {
    crate::check_journal_location(target, journal_dir)?;
    shown.validate()?;
    std::fs::create_dir_all(journal_dir)?;
    let t = Target::open_exclusive(target)?;
    ensure!(
        replan(&View(&t))? == *shown,
        "the disk changed since the preview; nothing was written. Look at the preview again"
    );
    t.sync()
        .context("a change on this drive could not survive a power cut, so nothing was written")?;
    let head = Header {
        format: FORMAT.into(),
        tool_version: env!("CARGO_PKG_VERSION").into(),
        created_unix: now_unix(),
        target: std::path::absolute(target)
            .map_or(target.into(), |p| p.to_string_lossy().into_owned()),
        change: shown.clone(),
    };
    let (path, mut log) = Log::create(journal_dir, head)?;
    check(&t, &log, false)?;
    if let Err(e) = forward(&t, &mut log, say) {
        let back = backward(&t, &mut log, say);
        t.reread_table();
        return Err(e.context(match back {
            Ok(()) => "the change failed and everything was put back".to_string(),
            Err(b) => format!(
                "the change stopped partway and could not be put back now ({b:#}). Do not use or repair this drive. Finish with `diskwitness repair resume` or go back with `diskwitness repair undo`, using the journal {}",
                path.display()
            ),
        }));
    }
    Ok(finish(&t, &path))
}

fn reopen(journal: &Path, target: Option<&str>) -> Result<(Log, Target)> {
    let log = Log::open(journal)?;
    let target = target.unwrap_or(&log.head.target).to_string();
    let file = std::path::absolute(journal)?;
    crate::check_journal_location(&target, file.parent().unwrap_or(&file))?;
    let t = Target::open_exclusive(&target)?;
    Ok((log, t))
}

/// Finish a change that was interrupted.
pub fn resume(journal: &Path, target: Option<&str>, say: Progress) -> Result<Outcome> {
    let (mut log, t) = reopen(journal, target)?;
    match log.state() {
        "undone" => bail!("this change was undone; to make it, start it again"),
        "complete" => bail!("this change is already complete"),
        _ => {}
    }
    check(&t, &log, false)?;
    forward(&t, &mut log, say)?;
    Ok(finish(&t, journal))
}

/// Take back a change, whether it is complete or was interrupted.
pub fn undo(journal: &Path, target: Option<&str>, say: Progress) -> Result<Outcome> {
    let (mut log, t) = reopen(journal, target)?;
    if log.state() == "undone" {
        bail!("this change is already undone");
    }
    check(&t, &log, true)?;
    backward(&t, &mut log, say)?;
    Ok(finish(&t, journal))
}

#[cfg(test)]
mod tests {
    //! A disk and a journal that lose power after a given number of steps.
    //! What was not yet confirmed as stored then survives sector by sector at
    //! random, as in a real drive's cache.
    use super::*;
    use std::sync::{Arc, Mutex};

    const S: usize = SECTOR as usize;

    struct State {
        disk: Vec<u8>,
        cache: Vec<(usize, Vec<u8>)>,
        journal: Vec<u8>,
        left: usize,
        dead: bool,
        seed: u64,
    }
    #[derive(Clone)]
    struct Sim(Arc<Mutex<State>>);

    impl State {
        fn random(&mut self) -> u64 {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            self.seed
        }
        /// Count one step; at the last one the power goes.
        fn step(&mut self) -> Result<()> {
            ensure!(!self.dead, "no power");
            if self.left == 0 {
                self.dead = true;
                for (o, b) in std::mem::take(&mut self.cache) {
                    if self.random().is_multiple_of(2) {
                        self.disk[o..o + S].copy_from_slice(&b);
                    }
                }
                bail!("power cut");
            }
            self.left -= 1;
            Ok(())
        }
    }

    impl Disk for Sim {
        fn size(&self) -> u64 {
            self.0.lock().unwrap().disk.len() as u64
        }
        fn read(&self, at: u64, len: usize) -> Result<Vec<u8>> {
            let s = self.0.lock().unwrap();
            ensure!(!s.dead, "no power");
            let at = at as usize;
            let mut b = s.disk[at..at + len].to_vec();
            for (o, d) in &s.cache {
                if (at..at + len).contains(o) {
                    b[o - at..o - at + S].copy_from_slice(d);
                }
            }
            Ok(b)
        }
        fn write(&self, at: u64, data: &[u8]) -> Result<()> {
            let mut s = self.0.lock().unwrap();
            for (i, d) in data.chunks(S).enumerate() {
                s.cache.push((at as usize + i * S, d.to_vec()));
            }
            s.step()
        }
        fn sync(&self) -> Result<()> {
            let mut s = self.0.lock().unwrap();
            s.step()?;
            for (o, b) in std::mem::take(&mut s.cache) {
                s.disk[o..o + S].copy_from_slice(&b);
            }
            Ok(())
        }
    }

    impl Store for Sim {
        fn put(&mut self, at: u64, bytes: &[u8]) -> Result<()> {
            let mut s = self.0.lock().unwrap();
            ensure!(!s.dead, "no power");
            let r = s.step();
            let n = match r {
                Ok(()) => bytes.len(),
                Err(_) => s.random() as usize % (bytes.len() + 1),
            };
            s.journal.truncate(at as usize);
            s.journal.extend(&bytes[..n]);
            r
        }
    }

    const DISK: usize = 150;

    fn start(from: usize, to: usize, len: usize, piece: usize) -> (Vec<u8>, Change) {
        let mut disk: Vec<u8> = (0..DISK * S).map(|i| (i * i / 7 + i / 300) as u8).collect();
        let table = |v: u8| vec![v; 2 * S];
        disk[S..3 * S].copy_from_slice(&table(1));
        let patch = |sector: usize, old: Vec<u8>, new: Vec<u8>| Patch {
            offset: (sector * S) as u64,
            what: "test".into(),
            old,
            new,
        };
        let m = Move {
            from: (from * S) as u64,
            to: (to * S) as u64,
            len: (len * S) as u64,
            piece: (piece * S) as u64,
        };
        let boot = disk[from * S..(from + 1) * S].to_vec();
        let mut fixed = boot.clone();
        fixed[28] ^= 0x55;
        let mut stages = Vec::new();
        let mut before = 1;
        if m.overlaps() {
            stages.push(Stage::Write(vec![patch(1, table(1), table(2))]));
            before = 2;
        }
        stages.push(Stage::Copy(m));
        stages.push(Stage::Write(vec![
            patch(to, boot, fixed),
            patch(1, table(before), table(3)),
        ]));
        let change = Change {
            id: "move".into(),
            title: String::new(),
            steps: vec![],
            warnings: vec![],
            disk_size: disk.len() as u64,
            stages,
            fit: None,
        };
        change.validate().unwrap();
        (disk, change)
    }

    fn sim(disk: Vec<u8>, journal: Vec<u8>, left: usize, seed: u64) -> (Sim, Log) {
        let s = Sim(Arc::new(Mutex::new(State {
            disk,
            cache: vec![],
            journal: journal.clone(),
            left,
            dead: false,
            seed: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
        })));
        let log = Log::parse(&journal, Box::new(s.clone())).unwrap();
        (s, log)
    }

    fn header(change: &Change) -> Vec<u8> {
        let head = Header {
            format: FORMAT.into(),
            tool_version: String::new(),
            created_unix: 0,
            target: String::new(),
            change: change.clone(),
        };
        line(&serde_json::to_string(&head).unwrap()).into_bytes()
    }

    /// Run in one direction until done or the power goes.
    fn run(
        disk: &[u8],
        journal: &[u8],
        left: usize,
        seed: u64,
        back: bool,
    ) -> (Vec<u8>, Vec<u8>, bool) {
        let (s, mut log) = sim(disk.to_vec(), journal.to_vec(), left, seed);
        if log.state() == "interrupted" || (back && log.state() == "complete") {
            let r = check(&s, &log, back).and_then(|()| match back {
                true => backward(&s, &mut log, &mut |_, _| {}),
                false => forward(&s, &mut log, &mut |_, _| {}),
            });
            let dead = s.0.lock().unwrap().dead;
            assert!(r.is_ok() || dead, "{:?} at {:?}", r, log.at);
        }
        let s = s.0.lock().unwrap();
        (s.disk.clone(), s.journal.clone(), !s.dead)
    }

    fn verify(disk: &[u8], journal: &[u8], original: &[u8], c: &Change) {
        let (_, log) = sim(disk.to_vec(), journal.to_vec(), 0, 0);
        let (_, m) = c.copy().unwrap();
        let (from, to, len) = (m.from as usize, m.to as usize, m.len as usize);
        let mut want = original.to_vec();
        let mut skip = to..to + len;
        match log.state() {
            "complete" => {
                want[S..3 * S].fill(3);
                want.copy_within(from..from + len, to);
                want[to + 28] ^= 0x55;
                skip = from..from + len;
            }
            "undone" => {}
            _ => panic!("not finished"),
        }
        // Space that is free afterwards may hold anything.
        for i in 0..want.len() {
            let kept = if log.state() == "complete" {
                to..to + len
            } else {
                from..from + len
            };
            assert!(
                disk[i] == want[i] || (skip.contains(&i) && !kept.contains(&i)),
                "byte {i} is wrong when {}",
                log.state()
            );
        }
    }

    #[test]
    fn survives_power_cuts_at_every_step_twice() {
        let far = DISK;
        for (from, to, len, piece) in [
            (40, 35, 23, 5),
            (35, 40, 23, 5),
            (40, 39, 6, 1),
            (39, 40, 6, 1),
            (40, 33, 20, 3),
            (30, 90, 23, 5),
            (90, 30, 20, 20),
            (30, 53, 23, 23),
        ] {
            let (disk, change) = start(from, to, len, piece);
            let head = header(&change);
            for first in 0..=far {
                let (d1, j1, finished) = run(&disk, &head, first, first as u64 + 1, false);
                for back in [false, true] {
                    for second in 0..=far {
                        let seed = (first * 1000 + second) as u64 + 7;
                        let (d2, j2, end) = run(&d1, &j1, second, seed, back);
                        // Finish in either direction.
                        for last in [false, true] {
                            let (d3, j3, ok) = run(&d2, &j2, usize::MAX, 3, last);
                            assert!(ok);
                            verify(&d3, &j3, &disk, &change);
                        }
                        if end {
                            break;
                        }
                    }
                }
                if finished {
                    assert!(first > 5);
                    break;
                }
                assert!(first < far, "never finished");
            }
        }
    }

    #[test]
    fn a_partition_used_after_an_interruption_is_not_lost() {
        let (disk, change) = start(30, 90, 23, 5);
        let (mut d, j, _) = run(&disk, &header(&change), 8, 1, false);
        // The old place is still the one in use, and a file changes there.
        // Pieces are copied from the end.
        d[52 * S] ^= 0xFF;
        let (s, log) = sim(d.clone(), j.clone(), usize::MAX, 1);
        assert_eq!(log.state(), "interrupted");
        let e = check(&s, &log, false).unwrap_err().to_string();
        assert!(e.contains("still complete at its old place"), "{e}");
        let (after, _, _) = run(&d, &j, usize::MAX, 1, true);
        assert_eq!(after[30 * S..53 * S], d[30 * S..53 * S]);
        assert_eq!(after[S..3 * S], disk[S..3 * S]);
    }

    #[test]
    fn undo_refuses_when_files_changed_since() {
        for to in [35, 90] {
            let (disk, change) = start(40, to, 23, 5);
            let (mut d, j, _) = run(&disk, &header(&change), usize::MAX, 1, false);
            d[(to + 9) * S] ^= 1;
            let (s, log) = sim(d, j, usize::MAX, 1);
            assert_eq!(log.state(), "complete");
            let e = check(&s, &log, true).unwrap_err().to_string();
            assert!(e.contains("would lose data"), "{e}");
        }
    }

    #[test]
    fn damaged_journals_are_refused() {
        let (_, change) = start(40, 35, 23, 5);
        let good = header(&change);
        let parse = |b: &[u8]| Log::parse(b, Box::new(sim(vec![], good.clone(), 0, 0).0)).is_ok();
        assert!(parse(&good));
        for i in (0..good.len()).step_by(97) {
            let mut b = good.clone();
            b[i] ^= 4;
            assert!(!parse(&b));
            assert!(!parse(&good[..i]));
        }
        let mut c = change;
        let Stage::Copy(m) = &mut c.stages[1] else {
            panic!()
        };
        m.piece *= 2; // longer than the distance: not safe
        assert!(!parse(&header(&c)));
    }
}
