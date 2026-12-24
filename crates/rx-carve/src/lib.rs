//! Signature carving. Each format is a [`Carver`] plugin: a header pattern
//! plus a parser that walks the format's own structure to find its exact
//! length. A hit is only reported when that structural walk succeeds, so
//! carved files are not padded with trailing garbage.

pub mod classify;
mod documents;
pub mod formats;
pub mod join;
mod jpeg;
mod kind;
mod media;
mod more;
mod packed;
pub mod quality;
mod unpack;

use rx_media::BlockSource;
use serde::Serialize;

/// Result of parsing a buffer that starts at a candidate header.
#[derive(Debug, PartialEq, Eq)]
pub enum Parse {
    /// Structure validated; file is this many bytes.
    Len(u64),
    /// Need a larger window to decide.
    NeedMore,
    /// Not a valid instance of this format.
    Invalid,
}

pub trait Carver: Send + Sync {
    fn name(&self) -> &'static str;
    fn ext(&self) -> &'static str;
    /// Header patterns, one of which must appear in the file, `skip` bytes
    /// from its start.
    fn headers(&self) -> &'static [&'static [u8]];
    /// Where in the file the header patterns stand.
    fn skip(&self) -> usize {
        0
    }
    /// Does this look like the start of such a file?
    fn starts(&self, data: &[u8]) -> bool {
        data.get(self.skip()..)
            .is_some_and(|d| self.headers().iter().any(|h| d.starts_with(h)))
    }
    /// Largest file this carver will accept.
    fn max_len(&self) -> u64;
    /// Find the file's length. The default grows an in-memory window and
    /// calls [`Carver::parse`]; formats with headers that state their size
    /// override this to read only what they need.
    fn length(&self, src: &dyn BlockSource, off: u64) -> Option<u64> {
        let avail = src.size().saturating_sub(off).min(self.max_len());
        let mut win = (64 * 1024).min(avail);
        loop {
            let buf = src.read_vec(off, win as usize).ok()?;
            match self.parse(&buf, win >= avail) {
                Parse::Len(n) if n <= buf.len() as u64 => return Some(n),
                Parse::Len(_) | Parse::Invalid => return None,
                Parse::NeedMore if win >= avail => return None,
                Parse::NeedMore => win = (win * 4).min(avail),
            }
        }
    }
    /// The usual extension for this one: a ZIP may be a Word document.
    fn ext_of(&self, _src: &dyn BlockSource, _off: u64, _len: u64) -> &'static str {
        self.ext()
    }
    /// Parse `buf` (starting at the header). `eof` is true when `buf` is the
    /// largest window available.
    fn parse(&self, _buf: &[u8], _eof: bool) -> Parse {
        Parse::Invalid
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub offset: u64,
    pub len: u64,
    pub format: &'static str,
    pub ext: &'static str,
}

#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Only test offsets that are multiples of this (512 for disks; 1 to
    /// search inside files, e.g. a partly encrypted container).
    pub align: u64,
    /// After a hit, continue scanning after its end instead of inside it.
    pub skip_hits: bool,
    pub start: u64,
    pub end: Option<u64>,
    /// Set to stop the operation early (GUI Stop button).
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            align: 512,
            skip_hits: true,
            start: 0,
            end: None,
            cancel: None,
        }
    }
}

pub fn default_carvers() -> Vec<Box<dyn Carver>> {
    let mut v = formats::all();
    v.extend(more::all());
    v.extend(media::all());
    v.extend(documents::all());
    v.extend(packed::all());
    v
}

/// Finds the carvers that may know the data at a place, by one byte of it, so
/// that a scan does not slow down with every format added.
struct Index {
    /// Place of the byte, and for each value of it the carvers, by number.
    by_place: Vec<(usize, Vec<Vec<usize>>)>,
}
impl Index {
    fn new(carvers: &[Box<dyn Carver>]) -> Self {
        let mut by_place: Vec<(usize, Vec<Vec<usize>>)> = Vec::new();
        for (n, c) in carvers.iter().enumerate() {
            let at = match by_place.iter().position(|(p, _)| *p == c.skip()) {
                Some(i) => i,
                None => {
                    by_place.push((c.skip(), vec![Vec::new(); 256]));
                    by_place.len() - 1
                }
            };
            for h in c.headers() {
                let list = &mut by_place[at].1[h[0] as usize];
                if list.last() != Some(&n) {
                    list.push(n);
                }
            }
        }
        Self { by_place }
    }
    /// Carvers whose header is at the start of `data`, in their usual order.
    fn find(&self, carvers: &[Box<dyn Carver>], data: &[u8], out: &mut Vec<usize>) {
        out.clear();
        for (place, table) in &self.by_place {
            let Some(b) = data.get(*place) else { continue };
            let list = table[*b as usize].iter();
            out.extend(list.filter(|n| carvers[**n].starts(data)));
        }
        out.sort_unstable();
    }
}

/// Scan a source for files. `on_hit` is called for each validated hit;
/// `progress` receives the current offset roughly every chunk.
pub fn scan(
    src: &dyn BlockSource,
    carvers: &[Box<dyn Carver>],
    opts: &ScanOptions,
    mut on_hit: impl FnMut(&Hit),
    progress: impl FnMut(u64),
) -> Vec<Hit> {
    let mut hits = Vec::new();
    scan_all(
        src,
        carvers,
        opts,
        |h| {
            on_hit(h);
            hits.push(h.clone());
            opts.skip_hits
        },
        |_, _| {},
        progress,
    );
    hits
}

/// Like [`scan`], but `on_hit` says whether to go on after the file's end
/// (true) or look inside it too, and `on_miss` is told of places that start
/// like a file, with the name of the format, whose structure then breaks.
pub fn scan_all(
    src: &dyn BlockSource,
    carvers: &[Box<dyn Carver>],
    opts: &ScanOptions,
    mut on_hit: impl FnMut(&Hit) -> bool,
    mut on_miss: impl FnMut(u64, &'static str),
    mut progress: impl FnMut(u64),
) {
    const CHUNK: u64 = 4 << 20;
    let max_hdr = carvers
        .iter()
        .flat_map(|c| c.headers().iter().map(|h| c.skip() + h.len()))
        .max()
        .unwrap_or(1) as u64;
    let index = Index::new(carvers);
    let mut known = Vec::new();
    let end = opts.end.unwrap_or(src.size()).min(src.size());
    let align = opts.align.max(1);
    let mut pos = opts.start.div_ceil(align) * align;

    while pos < end {
        if opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            break;
        }
        let chunk_end = (pos + CHUNK).min(end);
        let Ok(buf) = src.read_vec(pos, (chunk_end - pos + max_hdr) as usize) else {
            pos = chunk_end;
            continue;
        };
        let mut next = chunk_end;
        let mut i = 0u64;
        while pos + i < chunk_end {
            let at = &buf[i as usize..];
            let mut advanced = None;
            let mut miss = None;
            index.find(carvers, at, &mut known);
            for c in known.iter().map(|n| &carvers[*n]) {
                if let Some(len) = c.length(src, pos + i) {
                    let h = Hit {
                        offset: pos + i,
                        len,
                        format: c.name(),
                        ext: c.ext_of(src, pos + i, len),
                    };
                    miss = None;
                    if on_hit(&h) {
                        advanced = Some((pos + i + len).div_ceil(align) * align);
                    }
                    break;
                }
                miss = miss.or(Some(c.name()));
            }
            if let Some(name) = miss {
                on_miss(pos + i, name);
            }
            if let Some(a) = advanced {
                if a >= chunk_end {
                    next = a;
                    break;
                }
                i = a - pos;
            } else {
                i += align;
            }
        }
        progress(next.min(end));
        pos = next;
    }
}

/// Convenience: carve an in-memory buffer.
pub fn scan_bytes(data: &[u8], align: u64) -> Vec<Hit> {
    let m = rx_media::MemSource {
        name: "buffer".into(),
        data: data.to_vec(),
    };
    scan(
        &m,
        &default_carvers(),
        &ScanOptions {
            align,
            ..Default::default()
        },
        |_| {},
        |_| {},
    )
}
