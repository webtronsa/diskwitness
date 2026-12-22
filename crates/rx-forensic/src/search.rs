//! Keyword search over every byte of a source, so text in deleted and
//! unallocated space is found too. Each word is matched as plain text and as
//! UTF-16, the form Windows uses. [`documents`] then opens the PDFs, Office
//! files and ZIP archives, whose text is compressed on the drive. Encrypted
//! content is not decoded.

use aho_corasick::{AhoCorasick, MatchKind};
use anyhow::{bail, Result};
use rx_fs::undelete::Entry;
use rx_media::BlockSource;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub offset: u64,
    pub word: String,
    pub encoding: &'static str,
    /// Text around the match, with unprintable bytes as dots.
    pub context: String,
    /// The file that owns this part of the disk, when one is known.
    pub file: Option<String>,
    pub deleted: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct Found {
    pub hits: Vec<Hit>,
    /// Stopped at the limit: there are more.
    pub truncated: bool,
    /// Ranges that could not be read, so were not searched.
    pub unreadable: Vec<(u64, u64)>,
    /// Documents and archives opened by [`documents`].
    pub opened: usize,
    /// Documents that hold no readable text: locked, scanned or damaged.
    pub closed: Vec<String>,
}

/// Compressed kinds of document, up to `MAX_DOC` bytes each.
const PACKED: [&str; 12] = [
    "pdf", "docx", "docm", "xlsx", "xlsm", "pptx", "pptm", "odt", "ods", "odp", "epub", "zip",
];
const MAX_DOC: u64 = 256 << 20;

/// Search the text inside documents and archives, live and deleted, and add
/// what is found to `found`. The offset of such a hit is where its file starts.
pub fn documents(
    src: &dyn BlockSource,
    words: &[String],
    files: &[Entry],
    limit: usize,
    found: &mut Found,
    mut progress: impl FnMut(u64, u64) -> bool,
) -> Result<()> {
    let words: Vec<&String> = words.iter().filter(|w| !w.trim().is_empty()).collect();
    let ac = AhoCorasick::builder()
        .ascii_case_insensitive(true)
        .match_kind(MatchKind::Standard)
        .build(&words)?;
    let list: Vec<&Entry> = files
        .iter()
        .filter(|f| !f.is_dir && (1..=MAX_DOC).contains(&f.size))
        .filter(|f| {
            let ext = f.path.rsplit_once('.').map(|e| e.1.to_ascii_lowercase());
            ext.is_some_and(|e| PACKED.contains(&&*e))
        })
        .collect();
    for (i, f) in list.iter().enumerate() {
        if !progress(i as u64, list.len() as u64) {
            break;
        }
        let mut data = Vec::new();
        // Whatever could be read is still worth searching.
        let _ = rx_fs::undelete::recover(src, f, &mut data);
        let parts = rx_ai::text::parts(&data);
        if parts.is_empty() {
            found.closed.push(f.path.clone());
            continue;
        }
        found.opened += 1;
        for (inner, text) in parts {
            for m in ac.find_overlapping_iter(&text) {
                if found.hits.len() >= limit {
                    found.truncated = true;
                    return Ok(());
                }
                let first = f.extents.iter().find(|x| !x.sparse);
                found.hits.push(Hit {
                    offset: f.volume_offset + first.map_or(0, |x| x.offset),
                    word: words[m.pattern().as_usize()].clone(),
                    encoding: "inside",
                    context: context(text.as_bytes(), m.start(), m.end(), false),
                    file: Some(if inner.is_empty() {
                        f.path.clone()
                    } else {
                        format!("{} > {inner}", f.path)
                    }),
                    deleted: f.deleted,
                });
            }
        }
    }
    Ok(())
}

/// Search `src`. `files` maps hits to files. `progress` returns false to stop.
pub fn search(
    src: &dyn BlockSource,
    words: &[String],
    files: &[Entry],
    limit: usize,
    mut progress: impl FnMut(u64, u64) -> bool,
) -> Result<Found> {
    let words: Vec<&String> = words.iter().filter(|w| !w.trim().is_empty()).collect();
    if words.is_empty() {
        bail!("no words to search for");
    }
    let mut patterns: Vec<Vec<u8>> = vec![];
    for w in &words {
        patterns.push(w.as_bytes().to_vec());
        patterns.push(w.encode_utf16().flat_map(|u| u.to_le_bytes()).collect());
    }
    let ac = AhoCorasick::builder()
        .ascii_case_insensitive(true)
        .match_kind(MatchKind::Standard)
        .build(&patterns)?;
    let longest = patterns.iter().map(|p| p.len()).max().unwrap_or(1) as u64;

    // Byte ranges on the source → file, to name the owner of a hit.
    let mut owners: Vec<(u64, u64, usize)> = files
        .iter()
        .enumerate()
        .flat_map(|(i, f)| {
            f.extents
                .iter()
                .filter(|x| !x.sparse)
                .map(move |x| (f.volume_offset + x.offset, x.len, i))
        })
        .collect();
    owners.sort_unstable();
    let widest = owners.iter().map(|o| o.1).max().unwrap_or(0);
    let owner = |at: u64| -> Option<&Entry> {
        let end = owners.partition_point(|o| o.0 <= at);
        owners[..end]
            .iter()
            .rev()
            .take_while(|o| at - o.0 < widest)
            .filter(|o| at - o.0 < o.1)
            .map(|o| &files[o.2])
            // Space now used by a live file belongs to it.
            .min_by_key(|f| f.deleted)
    };

    const CHUNK: u64 = 4 << 20;
    const SMALL: u64 = 4096;
    let mut out = Found::default();
    let size = src.size();
    let mut at = 0u64;
    'outer: while at < size {
        if !progress(at, size) {
            break;
        }
        let len = CHUNK.min(size - at);
        let want = (len + longest - 1).min(size - at) as usize;
        let buf = match src.read_vec(at, want) {
            Ok(b) => b,
            Err(_) => {
                // Read around the bad spot in small steps.
                let mut b = Vec::with_capacity(want);
                while b.len() < want {
                    let o = at + b.len() as u64;
                    let n = SMALL.min((want - b.len()) as u64) as usize;
                    match src.read_vec(o, n) {
                        Ok(x) => b.extend(x),
                        Err(_) => {
                            b.resize(b.len() + n, 0);
                            match out.unreadable.last_mut() {
                                Some(l) if o <= l.0 + l.1 => l.1 = l.1.max(o + n as u64 - l.0),
                                _ => out.unreadable.push((o, n as u64)),
                            }
                        }
                    }
                }
                b
            }
        };
        for m in ac.find_overlapping_iter(&buf) {
            if m.start() as u64 >= len {
                continue; // found again in the next chunk
            }
            if out.hits.len() >= limit {
                out.truncated = true;
                break 'outer;
            }
            let p = m.pattern().as_usize();
            let offset = at + m.start() as u64;
            let f = owner(offset);
            out.hits.push(Hit {
                offset,
                word: words[p / 2].clone(),
                encoding: ["text", "utf-16"][p % 2],
                context: context(&buf, m.start(), m.end(), p % 2 == 1),
                file: f.map(|f| f.path.clone()),
                deleted: f.is_some_and(|f| f.deleted),
            });
        }
        at += len;
    }
    Ok(out)
}

pub fn write_csv(f: &Found, mut w: impl std::io::Write) -> std::io::Result<()> {
    writeln!(w, "offset,word,encoding,state,file,context")?;
    for h in &f.hits {
        writeln!(
            w,
            "{},{},{},{},{},{}",
            h.offset,
            crate::csv(&h.word),
            h.encoding,
            match (&h.file, h.deleted) {
                (None, _) => "no file",
                (_, true) => "deleted",
                _ => "live",
            },
            crate::csv(h.file.as_deref().unwrap_or("")),
            crate::csv(&h.context)
        )?;
    }
    Ok(())
}

fn context(b: &[u8], start: usize, end: usize, wide: bool) -> String {
    let step = if wide { 2 } else { 1 };
    let from = start - (start / step).min(32) * step;
    let to = (end + 32 * step).min(b.len());
    let text = if wide {
        let u: Vec<u16> = b[from..to]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(&b[from..to]).into_owned()
    };
    text.chars()
        .map(|c| {
            if c.is_control() || c == '\u{fffd}' {
                '.'
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::MemSource;

    #[test]
    fn finds_text_and_utf16_across_chunks() {
        let mut data = vec![0u8; (4 << 20) + 5000];
        data[100..108].copy_from_slice(b"INVOICE7");
        let edge = (4 << 20) - 3; // straddles the read boundary
        data[edge..edge + 7].copy_from_slice(b"invoice");
        let w: Vec<u8> = "Invoice"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        let far = (4 << 20) + 901; // odd offset
        data[far..far + 14].copy_from_slice(&w);
        let src = MemSource {
            name: "m".into(),
            data,
        };
        let r = search(&src, &["invoice".into()], &[], 100, |_, _| true).unwrap();
        let got: Vec<(u64, &str)> = r.hits.iter().map(|h| (h.offset, h.encoding)).collect();
        assert_eq!(
            got,
            [(100, "text"), (edge as u64, "text"), (far as u64, "utf-16")]
        );
        assert!(r.hits[0].context.contains("INVOICE7"));
        let r = search(&src, &["invoice".into()], &[], 1, |_, _| true).unwrap();
        assert!(r.truncated && r.hits.len() == 1);
    }
}
