//! The blocks of a tape file as one run of bytes.

use crate::{Object, Reel};
use anyhow::Result;
use std::collections::VecDeque;

#[derive(PartialEq)]
enum Stop {
    No,
    Mark,
    End,
}

pub struct Stream<'a> {
    reel: &'a mut dyn Reel,
    buf: Vec<u8>,
    from: usize,
    /// Bytes used so far.
    pub at: u64,
    /// Blocks that could not be read.
    pub bad: u64,
    usual: usize,
    across: bool,
    stop: Stop,
    holes: Vec<(u64, u64)>,
    marks: VecDeque<u64>,
    base: u64,
}

impl<'a> Stream<'a> {
    /// From where the reel is now to the next mark.
    pub fn new(reel: &'a mut dyn Reel) -> Self {
        Self {
            reel,
            buf: Vec::new(),
            from: 0,
            at: 0,
            bad: 0,
            usual: 10240,
            across: false,
            stop: Stop::No,
            holes: Vec::new(),
            marks: VecDeque::new(),
            base: 0,
        }
    }

    /// Go on past marks, to the end of the tape.
    pub fn across_marks(&mut self) {
        self.across = true;
        if self.stop == Stop::Mark {
            self.stop = Stop::No;
            self.marks.push_back(self.at + self.held() as u64);
        }
    }

    pub fn at_end(&self) -> bool {
        self.stop == Stop::End
    }

    fn held(&self) -> usize {
        self.buf.len() - self.from
    }

    fn more(&mut self) -> Result<bool> {
        if self.stop != Stop::No {
            return Ok(false);
        }
        if self.from > 1 << 20 || self.from == self.buf.len() {
            self.buf.drain(..self.from);
            self.from = 0;
        }
        let end = self.at + self.held() as u64;
        match self.reel.read()? {
            Object::Data(d) => {
                if !d.is_empty() {
                    self.usual = d.len();
                }
                self.buf.extend_from_slice(&d);
            }
            Object::Bad(d) => {
                // Keep what follows in its place: a lost block most likely had
                // the size of the one before it.
                let n = if d.is_empty() { self.usual } else { d.len() };
                self.buf.extend_from_slice(&d);
                self.buf.resize(self.buf.len() - d.len() + n, 0);
                self.bad += 1;
                match self.holes.last_mut() {
                    Some(h) if h.1 == end => h.1 += n as u64,
                    _ => self.holes.push((end, end + n as u64)),
                }
            }
            Object::Mark if self.across => self.marks.push_back(end),
            Object::Mark => self.stop = Stop::Mark,
            Object::End => self.stop = Stop::End,
        }
        Ok(true)
    }

    /// Up to `n` bytes without using them; fewer only at the end.
    pub fn peek(&mut self, n: usize) -> Result<&[u8]> {
        while self.held() < n && self.more()? {}
        let n = n.min(self.held());
        Ok(&self.buf[self.from..self.from + n])
    }

    /// False if the end came first.
    pub fn skip(&mut self, mut n: u64) -> Result<bool> {
        loop {
            let h = n.min(self.held() as u64);
            self.from += h as usize;
            self.at += h;
            n -= h;
            if n == 0 {
                return Ok(true);
            }
            if !self.more()? {
                return Ok(false);
            }
        }
    }

    /// Was any part of this unreadable?
    pub fn damaged(&self, from: u64, to: u64) -> bool {
        let i = self.holes.partition_point(|h| h.1 <= from);
        self.holes.get(i).is_some_and(|h| h.0 < to)
    }

    /// Position after the last mark passed.
    pub fn since_mark(&mut self) -> u64 {
        while self.marks.front().is_some_and(|m| *m <= self.at) {
            self.base = self.marks.pop_front().unwrap_or(self.base);
        }
        self.at - self.base
    }
}
