//! Writes what was found into a folder. Names come from the tape and are not
//! trusted: nothing is ever created outside that folder or written over.

use crate::{Entry, Kind, Sink};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, ErrorKind, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Make one part of a path safe to create. `windows` adds the rules there.
pub fn clean(part: &str, windows: bool) -> String {
    let bad = |c: char| {
        matches!(c, '\0' | '/') || windows && (c.is_control() || "<>:\"|?*\\".contains(c))
    };
    let mut c: String = part
        .chars()
        .map(|ch| if bad(ch) { '_' } else { ch })
        .collect();
    let mut end = c.len().min(200);
    while !c.is_char_boundary(end) {
        end -= 1;
    }
    c.truncate(end);
    if windows {
        let kept = c.trim_end_matches(['.', ' ']).len();
        if kept < c.len() {
            c.truncate(kept);
            c.push('_');
        }
        let stem = c.split('.').next().unwrap_or("").trim_end();
        let stem = stem.to_ascii_uppercase();
        let port = |p: &str| {
            let n = stem.strip_prefix(p).map(|n| n.chars().collect::<Vec<_>>());
            matches!(n.as_deref(), Some(['0'..='9' | '¹' | '²' | '³']))
        };
        let device = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str());
        if device || port("COM") || port("LPT") {
            c.insert(0, '_');
        }
    }
    if matches!(c.as_str(), "" | "." | "..") {
        c = "_".into();
    }
    c
}

/// Called for every item with what is wrong with it and where it was saved.
type Done<'a> = Box<dyn FnMut(&Entry, Option<&str>, Option<&Path>) + 'a>;

/// Saves files, or only lists them if there is no folder.
pub struct Save<'a> {
    root: Option<PathBuf>,
    wanted: Box<dyn Fn(&Entry) -> bool + 'a>,
    done: Done<'a>,
    note: Box<dyn FnMut(String) + 'a>,
    current: Option<Current>,
    /// Saved files by the path on the tape, for hard links.
    saved: HashMap<String, PathBuf>,
}

struct Current {
    entry: Entry,
    wanted: bool,
    out: Option<(PathBuf, BufWriter<File>)>,
    /// Where the next byte goes.
    at: u64,
    problem: Option<String>,
}

impl<'a> Save<'a> {
    pub fn new(
        root: Option<&Path>,
        wanted: impl Fn(&Entry) -> bool + 'a,
        done: impl FnMut(&Entry, Option<&str>, Option<&Path>) + 'a,
        note: impl FnMut(String) + 'a,
    ) -> Result<Self> {
        let root = match root {
            Some(r) => {
                fs::create_dir_all(r).with_context(|| format!("creating {}", r.display()))?;
                Some(std::path::absolute(r)?)
            }
            None => None,
        };
        Ok(Self {
            root,
            wanted: Box::new(wanted),
            done: Box::new(done),
            note: Box::new(note),
            current: None,
            saved: HashMap::new(),
        })
    }
}

/// Try `name`, then `name (2)` and so on until `make` succeeds.
fn numbered(
    folder: &Path,
    name: &str,
    make: &mut dyn FnMut(&Path) -> io::Result<bool>,
) -> io::Result<PathBuf> {
    let dot = name.rfind('.').filter(|i| *i > 0).unwrap_or(name.len());
    let (stem, end) = name.split_at(dot);
    for n in 1..10_000 {
        let p = match n {
            1 => folder.join(name),
            n => folder.join(format!("{stem} ({n}){end}")),
        };
        if make(&p)? {
            return Ok(p);
        }
    }
    Err(io::Error::other("too many files with the same name"))
}

/// The folder for these path parts. Links that are in the way are not followed.
fn folders(root: &Path, parts: &[String]) -> io::Result<PathBuf> {
    let mut at = root.to_path_buf();
    for part in parts {
        at = numbered(&at, part, &mut |p| match fs::symlink_metadata(p) {
            Ok(m) => Ok(m.is_dir()),
            Err(e) if e.kind() == ErrorKind::NotFound => fs::create_dir(p).map(|()| true),
            Err(e) => Err(e),
        })?;
    }
    Ok(at)
}

fn parts(e: &Entry) -> Vec<String> {
    let older = e.older.map(|_| "deleted and older".to_string());
    let names = e.path.split('/').filter(|p| !matches!(*p, "" | "."));
    older
        .into_iter()
        .chain(names.map(|p| clean(p, cfg!(windows))))
        .collect()
}

fn create(root: &Path, e: &Entry) -> io::Result<(PathBuf, File)> {
    let mut parts = parts(e);
    let name = parts.pop().unwrap_or_else(|| "_".into());
    let folder = folders(root, &parts)?;
    let mut file = None;
    let path = numbered(&folder, &name, &mut |p| {
        if fs::symlink_metadata(p).is_ok() {
            return Ok(false);
        }
        match OpenOptions::new().write(true).create_new(true).open(p) {
            Ok(f) => file = Some(f),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(false),
            Err(e) => return Err(e),
        }
        Ok(true)
    })?;
    let file = file.ok_or_else(|| io::Error::other("not created"))?;
    Ok((path, file))
}

fn link(root: &Path, e: &Entry, to: &Path) -> io::Result<PathBuf> {
    let mut parts = parts(e);
    let name = parts.pop().unwrap_or_else(|| "_".into());
    let folder = folders(root, &parts)?;
    numbered(&folder, &name, &mut |p| {
        if fs::symlink_metadata(p).is_ok() {
            return Ok(false);
        }
        // Not every drive has hard links.
        fs::hard_link(to, p)
            .or_else(|_| fs::copy(to, p).map(|_| ()))
            .map(|()| true)
    })
}

fn full(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded)
}

impl Sink for Save<'_> {
    fn start(&mut self, e: &Entry) -> Result<bool> {
        let mut c = Current {
            entry: e.clone(),
            wanted: (self.wanted)(e),
            out: None,
            at: 0,
            problem: None,
        };
        if let (Some(root), true) = (&self.root, c.wanted) {
            let r = match e.kind {
                Kind::File => create(root, e).map(|(p, f)| {
                    c.out = Some((p, BufWriter::with_capacity(1 << 18, f)));
                }),
                Kind::Folder => folders(root, &parts(e)).map(|_| ()),
                _ => Ok(()),
            };
            if let Err(e) = r {
                if full(&e) {
                    return Err(e).context("the drive you are saving to is full");
                }
                c.problem = Some(format!("not saved: {e}"));
            }
        }
        let want = c.out.is_some();
        self.current = Some(c);
        Ok(want)
    }

    fn write(&mut self, at: u64, data: &[u8]) -> Result<()> {
        let Some(c) = &mut self.current else {
            return Ok(());
        };
        let Some((_, w)) = &mut c.out else {
            return Ok(());
        };
        if c.problem.is_some() {
            return Ok(());
        }
        let r = if at == c.at {
            Ok(0)
        } else {
            w.seek(SeekFrom::Start(at))
        };
        match r.and_then(|_| w.write_all(data)) {
            Ok(()) => c.at = at + data.len() as u64,
            Err(e) if full(&e) => return Err(e).context("the drive you are saving to is full"),
            Err(e) => c.problem = Some(format!("not saved completely: {e}")),
        }
        Ok(())
    }

    fn finish(&mut self, size: Option<u64>, damage: Option<&str>) -> Result<()> {
        let Some(mut c) = self.current.take() else {
            return Ok(());
        };
        let mut saved = None;
        if let Some((path, w)) = c.out.take() {
            let r = w.into_inner().map_err(|e| e.into_error()).and_then(|f| {
                if let Some(n) = size {
                    if f.metadata()?.len() != n {
                        f.set_len(n)?;
                    }
                }
                let since = c.entry.modified.and_then(|t| u64::try_from(t).ok());
                let time =
                    since.and_then(|t| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(t)));
                if let Some(t) = time {
                    // Nice to have; some drives cannot store it.
                    let _ = f.set_modified(t);
                }
                Ok(())
            });
            match r {
                Err(e) if full(&e) => {
                    return Err(e).context("the drive you are saving to is full");
                }
                Err(e) => c.problem = Some(format!("not saved completely: {e}")),
                Ok(()) => {}
            }
            if c.entry.format == "tar" {
                self.saved.insert(c.entry.path.clone(), path.clone());
            }
            saved = Some(path);
        } else if let (Some(root), Kind::Hardlink, true) = (&self.root, c.entry.kind, c.wanted) {
            let to = c.entry.link.as_ref().and_then(|l| self.saved.get(l));
            match to.map(|to| link(root, &c.entry, to)) {
                Some(Ok(p)) => saved = Some(p),
                Some(Err(e)) => c.problem = Some(format!("not saved: {e}")),
                None => c.problem = Some("the file it is a link to was not saved".into()),
            }
        }
        if c.wanted {
            let problem = c.problem.as_deref().or(damage);
            (self.done)(&c.entry, problem, saved.as_deref());
        }
        Ok(())
    }

    fn note(&mut self, text: String) {
        (self.note)(text);
    }
}
