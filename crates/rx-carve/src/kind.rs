//! What the readers in [`crate::media`], [`crate::documents`] and
//! [`crate::packed`] share: a carver made from plain functions, and a window
//! that moves along a file without reading it twice.

use crate::Carver;
use rx_media::BlockSource;

pub(crate) const MB: u64 = 1 << 20;
pub(crate) const GB: u64 = 1 << 30;

type Find = fn(&dyn BlockSource, u64) -> Option<u64>;
type Ext = fn(&dyn BlockSource, u64, u64) -> Option<&'static str>;

/// A format described by a few values and functions.
pub(crate) struct Kind {
    /// For people. The first word must not be one that `quality` checks,
    /// unless it has a check for this format.
    pub name: &'static str,
    pub ext: &'static str,
    pub max: u64,
    /// Where in the file the header patterns stand.
    pub skip: usize,
    pub heads: &'static [&'static [u8]],
    /// The file's exact length.
    pub find: Find,
    /// A better extension than `ext`, if there is one.
    pub kind: Option<Ext>,
}

impl Carver for Kind {
    fn name(&self) -> &'static str {
        self.name
    }
    fn ext(&self) -> &'static str {
        self.ext
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        self.heads
    }
    fn skip(&self) -> usize {
        self.skip
    }
    fn max_len(&self) -> u64 {
        self.max
    }
    fn length(&self, src: &dyn BlockSource, off: u64) -> Option<u64> {
        let len = (self.find)(src, off)?;
        (len > 0 && len <= self.max && off.checked_add(len)? <= src.size()).then_some(len)
    }
    fn ext_of(&self, src: &dyn BlockSource, off: u64, len: u64) -> &'static str {
        self.kind.and_then(|k| k(src, off, len)).unwrap_or(self.ext)
    }
}

/// Reads along a file that starts at `off`.
pub(crate) struct Reader<'a> {
    src: &'a dyn BlockSource,
    off: u64,
    /// Bytes from the file's start to the end of the drive.
    pub left: u64,
    at: u64,
    buf: Vec<u8>,
    window: usize,
}

impl<'a> Reader<'a> {
    pub fn new(src: &'a dyn BlockSource, off: u64) -> Self {
        Self {
            src,
            off,
            left: src.size().saturating_sub(off),
            at: 0,
            buf: Vec::new(),
            // Most places that look like a header are not one: read little.
            window: 4096,
        }
    }

    /// Up to `n` bytes at `p`, fewer only at the end of the drive.
    pub fn peek(&mut self, p: u64, n: usize) -> &[u8] {
        let have = self.at + self.buf.len() as u64;
        let want = p.saturating_add(n as u64).min(self.left);
        if p < self.at || want > have {
            let size = self.window.max(n);
            self.window = 256 << 10;
            self.buf = p
                .checked_add(self.off)
                .and_then(|o| self.src.read_vec(o, size).ok())
                .unwrap_or_default();
            self.at = p;
        }
        let from = ((p - self.at) as usize).min(self.buf.len());
        &self.buf[from..(from + n).min(self.buf.len())]
    }

    /// Exactly `n` bytes at `p`.
    pub fn full(&mut self, p: u64, n: usize) -> Option<&[u8]> {
        let b = self.peek(p, n);
        (b.len() == n).then_some(b)
    }

    /// The next piece from `p` on, as much as is at hand; empty at the end.
    pub fn some(&mut self, p: u64) -> &[u8] {
        self.peek(p, 1);
        &self.buf[((p - self.at) as usize).min(self.buf.len())..]
    }

    /// `p` moved past a line break, or several.
    pub fn after_breaks(&mut self, mut p: u64) -> u64 {
        while matches!(self.peek(p, 1), [b'\r' | b'\n']) {
            p += 1;
        }
        p
    }

    /// Where `word` starts, at or after `from`, below `max`.
    pub fn search(&mut self, from: u64, word: &[u8], max: u64) -> Option<u64> {
        let mut p = from;
        while p < max.min(self.left) {
            // Pieces overlap, so that a word over an edge is seen.
            self.peek(p, word.len());
            let b = self.some(p);
            if b.len() < word.len() {
                return None;
            }
            if let Some(i) = memchr::memmem::find(b, word) {
                return Some(p + i as u64);
            }
            p += (b.len() - word.len() + 1) as u64;
        }
        None
    }

    /// Where text ends: the first byte that has no place in it, or `max`.
    pub fn text_end(&mut self, from: u64, max: u64) -> u64 {
        let mut p = from;
        while p < max {
            let b = self.some(p);
            if b.is_empty() {
                break;
            }
            if let Some(i) = b
                .iter()
                .position(|&c| c < 32 && !matches!(c, b'\t' | b'\n' | b'\r' | 12 | 27))
            {
                return (p + i as u64).min(max);
            }
            p += b.len() as u64;
        }
        p.min(max)
    }

    /// Past the tags some music files end with (APE and ID3).
    pub fn after_tags(&mut self, mut p: u64) -> u64 {
        let b = self.peek(p, 32);
        if b.starts_with(b"APETAGEX") && b.len() == 32 {
            // The size counts all but the header, which is flagged.
            p += 32 + crate::more::le32(b, 12);
        }
        if self.peek(p, 3) == b"TAG" {
            p += 128;
        }
        p
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::scan_bytes;

    /// Exact length and kind, once with zeros behind it, as in the rest of a
    /// cluster, and never a crash when the file is cut or changed.
    pub fn check(file: &[u8], ext: &str) {
        let mut d = vec![0; 512];
        d.extend(file);
        d.extend([0; 3000]);
        let h = scan_bytes(&d, 512);
        assert_eq!(h.len(), 1, "{ext}: {h:?}");
        assert_eq!(
            (h[0].offset, h[0].len, h[0].ext),
            (512, file.len() as u64, ext)
        );
        for cut in (1..file.len()).step_by((file.len() / 200).max(1)) {
            scan_bytes(&file[..cut], 512);
            let mut changed = file.to_vec();
            for b in [0, 0xFF, changed[cut] ^ 0x10] {
                changed[cut] = b;
                scan_bytes(&changed, 512);
            }
        }
    }

    #[test]
    fn a_word_over_the_edge_of_a_window_is_found() {
        let mut data = vec![b'a'; 1 << 20];
        for at in [4094, 4095, (256 << 10) + 4090, (1 << 20) - 4] {
            data[at..at + 4].copy_from_slice(b"WORD");
            let m = rx_media::MemSource {
                name: "m".into(),
                data: data.clone(),
            };
            let mut r = Reader::new(&m, 0);
            assert_eq!(r.search(0, b"WORD", GB), Some(at as u64));
            data[at..at + 4].copy_from_slice(b"aaaa");
        }
    }
}
