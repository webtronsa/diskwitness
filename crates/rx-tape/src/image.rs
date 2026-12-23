//! Images of tapes: SIMH .tap files, which keep block sizes and marks, and
//! plain files holding one block after the other.

use crate::{Object, Reel, MAX_BLOCK};
use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub fn open(path: &Path, block_size: usize) -> Result<Box<dyn Reel>> {
    if block_size == 0 || block_size > MAX_BLOCK {
        bail!("the block size must be 1 to {MAX_BLOCK} bytes");
    }
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    if !file.metadata()?.is_file() {
        bail!(
            "{} is neither a tape drive nor an image file",
            path.display()
        );
    }
    let size = file.seek(SeekFrom::End(0))?;
    let mut tap = Tap {
        name: path.display().to_string(),
        raw: Raw {
            file,
            size,
            window: Vec::new(),
            window_at: 0,
        },
        at: 0,
        block: 0,
        usual: 0,
        lost: 0,
        tries: 16 << 20,
        points: vec![(0, 0)],
        damage: 0,
        ended_early: false,
    };
    let mut head = [0; 512];
    let n = tap.raw.read(0, &mut head).unwrap_or(0);
    let known = crate::tar::is_header(&head[..n], false) || crate::mtf::is_block(&head[..n]);
    let named = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("tap"));
    if !known && (tap.looks_right() || named) {
        return Ok(Box::new(tap));
    }
    Ok(Box::new(Plain {
        name: tap.name,
        raw: tap.raw,
        block_size: block_size as u64,
        block: 0,
    }))
}

/// A file with a window over the part in use, since blocks can be tiny.
struct Raw {
    file: File,
    size: u64,
    window: Vec<u8>,
    window_at: u64,
}

impl Raw {
    /// Read as much of `buf` as there is.
    fn read(&mut self, at: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if at >= self.size {
            return Ok(0);
        }
        self.file.seek(SeekFrom::Start(at))?;
        let mut n = 0;
        while n < buf.len() {
            match self.file.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(n)
    }

    fn held(&self, at: u64) -> Option<u32> {
        let i = usize::try_from(at.checked_sub(self.window_at)?).ok()?;
        let b = self.window.get(i..i.checked_add(4)?)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn word(&mut self, at: u64) -> Option<u32> {
        if let Some(w) = self.held(at) {
            return Some(w);
        }
        let mut b = std::mem::take(&mut self.window);
        b.resize(1 << 16, 0);
        let n = self.read(at, &mut b).unwrap_or(0);
        b.truncate(n);
        self.window = b;
        self.window_at = at;
        self.held(at)
    }

    /// Like `word`, for a look far away.
    fn far_word(&mut self, at: u64) -> Option<u32> {
        if let Some(w) = self.held(at) {
            return Some(w);
        }
        let mut b = [0; 4];
        (self.read(at, &mut b).ok()? == 4).then(|| u32::from_le_bytes(b))
    }
}

struct Tap {
    name: String,
    raw: Raw,
    /// Place in the file.
    at: u64,
    block: u64,
    /// Size of the last good block.
    usual: u64,
    /// Blocks lost at a damaged spot, still to be reported.
    lost: u64,
    /// How many more places to try when looking for the next good block.
    tries: u64,
    /// Every so many blocks, where it is in the file.
    points: Vec<(u64, u64)>,
    damage: u64,
    ended_early: bool,
}

enum Frame {
    /// Place and length of the data, place of what follows, and if it is bad.
    Data(u64, u64, u64, bool),
    Mark(u64),
    End,
    Broken,
}

impl Tap {
    fn frame(&mut self, mut at: u64) -> Frame {
        loop {
            let Some(w) = self.raw.word(at) else {
                return Frame::End;
            };
            let len = (w & 0x0fff_ffff) as u64;
            match w {
                0 => return Frame::Mark(at + 4),
                0xffff_ffff => return Frame::End,
                // An erased stretch, and half of one.
                0xffff_fffe => at += 4,
                0xfffe_ffff => at += 2,
                _ if matches!(w >> 28, 7 | 15) => at += 4,
                0x8000_0000 => {
                    let two = self.raw.word(at + 4) == Some(w);
                    return Frame::Data(at + 4, 0, at + if two { 8 } else { 4 }, true);
                }
                _ => {
                    if len > MAX_BLOCK as u64 {
                        return Frame::Broken;
                    }
                    let data = at + 4;
                    let mut end = data + len + len % 2;
                    if self.raw.far_word(end) != Some(w) {
                        // Some programs leave out the padding.
                        end = data + len;
                        if len.is_multiple_of(2) || self.raw.far_word(end) != Some(w) {
                            return Frame::Broken;
                        }
                    }
                    match w >> 28 {
                        0 | 8 => return Frame::Data(data, len, end + 4, w >> 28 == 8),
                        // Private and descriptive records.
                        _ => at = end + 4,
                    }
                }
            }
        }
    }

    /// Does a good block, or the exact end of the file, come next?
    fn sound(&mut self, mut at: u64) -> bool {
        for _ in 0..4 {
            match self.frame(at) {
                Frame::Data(..) => return true,
                Frame::Mark(next) => at = next,
                Frame::End => return at >= self.raw.size || self.raw.word(at) == Some(u32::MAX),
                Frame::Broken => return false,
            }
        }
        true
    }

    fn looks_right(&mut self) -> bool {
        let mut at = 0;
        for _ in 0..64 {
            match self.frame(at) {
                Frame::Data(_, _, next, _) => return self.sound(next),
                Frame::Mark(next) => at = next,
                _ => return false,
            }
        }
        false
    }

    /// The next object, after getting past any damage. Moves on.
    fn step(&mut self) -> Frame {
        if self.lost > 0 {
            self.lost -= 1;
            self.block += 1;
            return Frame::Data(self.at, 0, self.at, true);
        }
        let last = self.points.last().map_or(0, |p| p.0);
        if self.block >= last + 1024 {
            self.points.push((self.block, self.at));
        }
        let mut f = self.frame(self.at);
        if matches!(f, Frame::Broken) {
            f = self.repair();
        }
        match f {
            Frame::Data(_, len, next, bad) => {
                if !bad {
                    self.usual = len;
                }
                self.at = next;
                self.block += 1;
            }
            Frame::Mark(next) => {
                self.at = next;
                self.block += 1;
            }
            Frame::End | Frame::Broken => return Frame::End,
        }
        f
    }

    fn repair(&mut self) -> Frame {
        let at = self.at;
        self.damage += 1;
        let w = self.raw.word(at).unwrap_or(0);
        let len = (w & 0x0fff_ffff) as u64;
        // Only the length after the data may be damaged.
        if matches!(w >> 28, 0 | 8) && len <= MAX_BLOCK as u64 {
            let next = at + 4 + len + len % 2 + 4;
            if next <= self.raw.size && (len == self.usual || self.sound(next)) {
                return Frame::Data(at + 4, len, next, true);
            }
        }
        // Look for the next good block.
        for p in at + 1..self.raw.size.min(at + (64 << 20)) {
            let w = self.raw.word(p).unwrap_or(0);
            let len = w & 0x0fff_ffff;
            if len == 0 || len as usize > MAX_BLOCK || !matches!(w >> 28, 0 | 8) {
                continue;
            }
            if self.tries == 0 {
                break;
            }
            self.tries -= 1;
            if let Frame::Data(_, _, next, _) = self.frame(p) {
                if self.sound(next) {
                    let one = self.usual + self.usual % 2 + 8;
                    let lost = if self.usual == 0 {
                        1
                    } else {
                        ((p - at + one / 2) / one).max(1)
                    };
                    self.lost = lost - 1;
                    return Frame::Data(at, 0, p, true);
                }
            }
        }
        self.ended_early = true;
        // The image may simply stop in the middle of a block.
        let left = self.raw.size.saturating_sub(at + 4);
        if matches!(w >> 28, 0 | 8) && len <= MAX_BLOCK as u64 && left > 0 && len + 4 > left {
            return Frame::Data(at + 4, len.min(left), self.raw.size, true);
        }
        Frame::End
    }
}

impl Reel for Tap {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn block(&self) -> u64 {
        self.block
    }

    fn seek(&mut self, partition: u32, block: u64) -> Result<()> {
        if partition != 0 {
            bail!("this image has one partition");
        }
        if block < self.block || block > self.block + 1024 {
            let i = self.points.partition_point(|p| p.0 <= block);
            let p = self.points[i.saturating_sub(1)];
            if block < self.block || p.0 > self.block {
                (self.block, self.at) = p;
                self.lost = 0;
            }
        }
        while self.block < block {
            if matches!(self.step(), Frame::End) {
                bail!("block {block} is past the end of the tape");
            }
        }
        Ok(())
    }

    fn read(&mut self) -> Result<Object> {
        Ok(match self.step() {
            Frame::Mark(_) => Object::Mark,
            Frame::Data(at, len, _, bad) => {
                let mut d = vec![0; len as usize];
                let n = self.raw.read(at, &mut d);
                let whole = matches!(n, Ok(n) if n == d.len());
                if bad || !whole {
                    Object::Bad(d)
                } else {
                    Object::Data(d)
                }
            }
            _ => Object::End,
        })
    }

    fn to_mark(&mut self) -> Result<bool> {
        loop {
            match self.step() {
                Frame::Mark(_) => return Ok(true),
                Frame::Data(..) => {}
                _ => return Ok(false),
            }
        }
    }

    fn notes(&mut self) -> Vec<String> {
        let mut n = Vec::new();
        if self.damage > 0 {
            n.push("the image itself is damaged; some blocks were lost".into());
        }
        if self.ended_early {
            n.push(format!("nothing readable after byte {}", self.at));
        }
        n
    }
}

struct Plain {
    name: String,
    raw: Raw,
    block_size: u64,
    block: u64,
}

impl Reel for Plain {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn block(&self) -> u64 {
        self.block
    }

    fn seek(&mut self, partition: u32, block: u64) -> Result<()> {
        if partition != 0 {
            bail!("this image has one partition");
        }
        self.block = block;
        Ok(())
    }

    fn read(&mut self) -> Result<Object> {
        let at = self.block.saturating_mul(self.block_size);
        let left = self.raw.size.saturating_sub(at);
        if left == 0 {
            return Ok(Object::End);
        }
        self.block += 1;
        let mut d = vec![0; left.min(self.block_size) as usize];
        let n = self.raw.read(at, &mut d);
        Ok(if matches!(n, Ok(n) if n == d.len()) {
            Object::Data(d)
        } else {
            Object::Bad(d)
        })
    }

    fn to_mark(&mut self) -> Result<bool> {
        self.block = self.raw.size.div_ceil(self.block_size);
        Ok(false)
    }
}
