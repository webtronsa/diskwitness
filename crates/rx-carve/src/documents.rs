//! Pages, books, mail, drawings, 3D models, maps and fonts.

use crate::kind::{Kind, Reader, GB, MB};
use crate::more::{be16, be32, get, le32, le64};
use crate::Carver;
use memchr::memmem;
use rx_media::BlockSource;

pub(crate) fn all() -> Vec<Box<dyn Carver>> {
    let kinds = [
        Kind {
            name: "Web pages (HTML)",
            ext: "html",
            max: 64 * MB,
            skip: 0,
            heads: &[
                b"<!DOCTYPE html",
                b"<!doctype html",
                b"<!DOCTYPE HTML",
                b"<!Doctype html",
                b"<html",
                b"<HTML",
                b"\xEF\xBB\xBF<!DOCTYPE html",
                b"\xEF\xBB\xBF<!DOCTYPE HTML",
                b"\xEF\xBB\xBF<html",
                b"<!--",
            ],
            find: |s, o| {
                // A remark can open other files too.
                if get(s, o, 4)? == b"<!--" {
                    xml_kind(s, o).filter(|k| k.0 == "html")?;
                }
                page(s, o, b"html")
            },
            kind: None,
        },
        Kind {
            name: "Vector pictures, maps and books in XML (SVG/GPX/KML/FB2/DAE)",
            ext: "svg",
            max: 512 * MB,
            skip: 0,
            heads: &[
                b"<?xml ",
                b"\xEF\xBB\xBF<?xml ",
                b"<svg",
                b"<gpx",
                b"<kml",
                b"<mxfile",
            ],
            find: |s, o| {
                let (_, tag) = xml_kind(s, o)?;
                page(s, o, tag)
            },
            kind: Some(|s, o, _| xml_kind(s, o).map(|k| k.0)),
        },
        Kind {
            name: "E-mail messages (EML)",
            ext: "eml",
            max: 256 * MB,
            skip: 0,
            heads: &[
                b"Return-Path: ",
                b"Received: ",
                b"Delivered-To: ",
                b"MIME-Version: ",
                b"Message-ID: ",
                b"X-Mozilla-Status: ",
                b"From: ",
                b"Date: ",
                b"Subject: ",
                b"DKIM-Signature: ",
                b"Mime-Version: ",
                b"ARC-",
                b"X-",
            ],
            find: |s, o| message(&mut Reader::new(s, o), 0),
            kind: None,
        },
        Kind {
            name: "Thunderbird and Unix mailboxes (MBOX)",
            ext: "mbox",
            max: 64 * GB,
            skip: 0,
            heads: &[b"From "],
            find: mailbox,
            kind: None,
        },
        Kind {
            name: "OneNote",
            ext: "one",
            max: 64 * GB,
            skip: 0,
            heads: &[b"\xE4\x52\x5C\x7B\x8C\xD8\xA7\x4D\xAE\xB1\x53\x78\xD0\x29\x96\xD3"],
            find: |s, o| Some(le64(&get(s, o, 256)?, 196)).filter(|n| *n >= 1024),
            kind: None,
        },
        Kind {
            name: "Kindle books (MOBI/AZW3)",
            ext: "mobi",
            max: 2 * GB,
            skip: 60,
            heads: &[b"BOOKMOBI", b"TEXtREAd"],
            find: kindle,
            kind: Some(|s, o, _| {
                let first = be32(&get(s, o + 78, 4)?, 0);
                (be32(&get(s, o + first, 40)?, 36) == 8).then_some("azw3")
            }),
        },
        Kind {
            name: "DjVu books",
            ext: "djvu",
            max: 4 * GB,
            skip: 0,
            heads: &[b"AT&TFORM"],
            find: |s, o| {
                let h = get(s, o, 16)?;
                h[12..15].eq(b"DJV").then(|| 12 + be32(&h, 8))
            },
            kind: None,
        },
        Kind {
            name: "Windows help (CHM)",
            ext: "chm",
            max: 2 * GB,
            skip: 0,
            heads: &[b"ITSF\x02\0\0\0", b"ITSF\x03\0\0\0"],
            find: |s, o| {
                let h = get(s, o, 88)?;
                let about = get(s, o.checked_add(le64(&h, 56))?, 24)?;
                (le32(&about, 0) == 0x1FE).then(|| le64(&about, 8))
            },
            kind: None,
        },
        // Design
        Kind {
            name: "InDesign",
            ext: "indd",
            max: 16 * GB,
            skip: 0,
            heads: &[b"\x06\x06\xED\xF5\xD8\x1D\x46\xE5\xBD\x31\xEF\xE7\xFE\x74\xB7\x1D"],
            find: indesign,
            kind: None,
        },
        Kind {
            name: "Drawing exchange (DXF)",
            ext: "dxf",
            max: 4 * GB,
            skip: 0,
            heads: &[
                b"  0\r\nSECTION\r\n",
                b"  0\nSECTION\n",
                b"0\nSECTION\n",
                b"0\r\nSECTION\r\n",
                b" 0\nSECTION\n",
                b" 0\r\nSECTION\r\n",
                b"999\n",
                b"999\r\n",
                b"  999\n",
                b"  999\r\n",
            ],
            find: |s, o| {
                let mut r = Reader::new(s, o);
                // A remark may come first.
                memmem::find(r.peek(0, 512), b"SECTION")?;
                let limit = r.text_end(0, 4 * GB);
                let mut p = 0;
                loop {
                    p = r.search(p, b"\nEOF", limit)? + 4;
                    if p >= limit || matches!(r.peek(p, 1), [b'\r' | b'\n']) {
                        return Some(r.after_breaks(p));
                    }
                }
            },
            kind: None,
        },
        Kind {
            name: "STEP models (STP)",
            ext: "step",
            max: 4 * GB,
            skip: 0,
            heads: &[b"ISO-10303-21;"],
            find: |s, o| closing_line(s, o, b"END-ISO-10303-21;"),
            kind: None,
        },
        Kind {
            name: "STL models (text form)",
            ext: "stl",
            max: 4 * GB,
            skip: 0,
            heads: &[b"solid ", b"solid\t"],
            find: |s, o| {
                memmem::find(Reader::new(s, o).peek(0, 1024), b"facet")?;
                closing_line(s, o, b"endsolid")
            },
            kind: None,
        },
        Kind {
            name: "Blender",
            ext: "blend",
            max: 64 * GB,
            skip: 0,
            heads: &[b"BLENDER"],
            find: blender,
            kind: None,
        },
        Kind {
            name: "FBX models",
            ext: "fbx",
            max: 16 * GB,
            skip: 0,
            heads: &[b"Kaydara FBX Binary  \0\x1A\0", b"; FBX "],
            find: |s, o| {
                if get(s, o, 1)?[0] == b'K' {
                    return fbx(s, o);
                }
                // The older form is text.
                let mut r = Reader::new(s, o);
                memmem::find(r.peek(0, 4096), b"FBXHeaderExtension:")?;
                Some(r.text_end(0, 4 * GB))
            },
            kind: None,
        },
        Kind {
            name: "glTF models (GLB)",
            ext: "glb",
            max: 4 * GB,
            skip: 0,
            heads: &[b"glTF\x02\0\0\0", b"glTF\x01\0\0\0"],
            find: |s, o| {
                let h = get(s, o, 20)?;
                (&h[16..20] == b"JSON" || h[4] == 1 && h[16..20] == [0; 4]).then(|| le32(&h, 8))
            },
            kind: None,
        },
        // Fonts
        Kind {
            name: "Fonts (TTF/OTF/WOFF)",
            ext: "ttf",
            max: 256 * MB,
            skip: 0,
            heads: &[
                b"\0\x01\0\0\0",
                b"OTTO\0",
                b"true\0",
                b"ttcf\0",
                b"wOFF",
                b"wOF2",
            ],
            find: font,
            kind: Some(|s, o, _| {
                Some(match &get(s, o, 4)?[..] {
                    b"OTTO" => "otf",
                    b"ttcf" => "ttc",
                    b"wOFF" => "woff",
                    b"wOF2" => "woff2",
                    _ => return None,
                })
            }),
        },
    ];
    kinds
        .into_iter()
        .map(|k| Box::new(k) as Box<dyn Carver>)
        .collect()
}

// ---------------------------------------------------------------- text with tags

/// Kinds of XML that are files of their own, by their outermost tag.
const XML: [(&str, &[u8]); 13] = [
    ("svg", b"svg"),
    ("gpx", b"gpx"),
    ("kml", b"kml"),
    ("tcx", b"TrainingCenterDatabase"),
    ("fb2", b"FictionBook"),
    ("enex", b"en-export"),
    ("dae", b"COLLADA"),
    ("drawio", b"mxfile"),
    ("musicxml", b"score-partwise"),
    ("html", b"html"),
    ("fcpxml", b"fcpxml"),
    ("ttml", b"tt"),
    ("mm", b"map"),
];

fn xml_kind(src: &dyn BlockSource, off: u64) -> Option<(&'static str, &'static [u8])> {
    let b = src.read_vec(off, 16 << 10).ok()?;
    let mut p = 0;
    // Remarks and declarations come before the outermost tag.
    loop {
        p += memchr::memchr(b'<', &b[p..])?;
        let rest = &b[p..];
        if rest.starts_with(b"<!--") {
            p += memmem::find(rest, b"-->")?;
        } else if rest.starts_with(b"<?") {
            p += memmem::find(rest, b"?>")?;
        } else if rest.starts_with(b"<!") {
            // A declaration can hold others in brackets.
            let end = memchr::memchr(b'>', rest)?;
            p += match memchr::memchr(b'[', &rest[..end]) {
                Some(_) => memmem::find(rest, b"]")?,
                None => end,
            };
        } else {
            break;
        }
    }
    let name = &b[p + 1..];
    let end = name
        .iter()
        .position(|c| !(c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b':')))?;
    // `svg:svg` is an svg too.
    let name = name[..end].rsplit(|c| *c == b':').next()?;
    XML.iter().find(|k| k.1 == name).copied()
}

/// Text up to the end of its outermost `tag`.
fn page(src: &dyn BlockSource, off: u64, tag: &[u8]) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let html = tag == b"html";
    let same = |b: &[u8]| {
        b.get(..tag.len())
            .is_some_and(|b| b == tag || html && b.eq_ignore_ascii_case(tag))
            && !b
                .get(tag.len())
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b':'))
    };
    let (mut p, mut depth) = (0u64, 0u32);
    let max = if html { 64 * MB } else { 512 * MB };
    while p < max {
        r.peek(p, 128);
        let b = r.some(p);
        let Some(i) = memchr::memchr2(b'<', 0, b) else {
            if b.is_empty() {
                return None;
            }
            p += b.len() as u64;
            continue;
        };
        if b[i] == 0 {
            return None;
        }
        p += i as u64 + 1;
        let b = r.peek(p, 96);
        let (closing, name) = match b.strip_prefix(b"/") {
            Some(n) => (true, n),
            None => (false, b),
        };
        // Only a prefix before the name, as in `svg:svg`.
        let prefix = name
            .iter()
            .position(|c| !c.is_ascii_alphanumeric())
            .filter(|i| name[*i] == b':')
            .map_or(0, |i| i + 1);
        if !(same(name) || same(&name[prefix..])) {
            continue;
        }
        if closing {
            depth = depth.saturating_sub(1);
            let end = r.search(p, b">", p + 256)? + 1;
            if depth == 0 || html {
                return Some(r.after_breaks(end));
            }
        } else if !html {
            let end = r.search(p, b">", p + MB)?;
            // `<svg .../>` closes itself.
            if r.peek(end - 1, 1) != b"/" {
                depth += 1;
            } else if depth == 0 {
                return Some(r.after_breaks(end + 1));
            }
        }
    }
    None
}

/// Text that closes with a line starting with `word`.
fn closing_line(src: &dyn BlockSource, off: u64, word: &[u8]) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let limit = r.text_end(0, 4 * GB);
    let p = r.search(0, word, limit)?;
    let mut end = p + word.len() as u64;
    while end < limit && !matches!(r.peek(end, 1), [b'\r' | b'\n']) {
        end += 1;
    }
    (end - p < 512).then(|| r.after_breaks(end))
}

// ---------------------------------------------------------------- mail

/// The header lines of a message at `p`: where they end, and all of them.
fn mail_head(r: &mut Reader, p: u64) -> Option<(u64, Vec<u8>)> {
    let b = r.peek(p, 64 << 10).to_vec();
    let mut at = 0;
    loop {
        let n = memchr::memchr(b'\n', &b[at..])?;
        let line = b[at..at + n].strip_suffix(b"\r").unwrap_or(&b[at..at + n]);
        at += n + 1;
        if line.is_empty() {
            break;
        }
        if line.contains(&0) {
            return None;
        }
        // `Name: value`, or more of the line before.
        let named = line
            .iter()
            .position(|c| !(c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
            .is_some_and(|i| i > 0 && line[i] == b':');
        if !(named || matches!(line[0], b' ' | b'\t')) {
            return None;
        }
    }
    let head = b[..at].to_vec();
    let has = |name: &str| {
        head.split(|c| *c == b'\n').any(|l| {
            l.get(..name.len())
                .is_some_and(|l| l.eq_ignore_ascii_case(name.as_bytes()))
        })
    };
    (has("From:") && (has("Date:") || has("Message-ID:") || has("Subject:")))
        .then_some((p + at as u64, head))
}

/// What a message says its parts are divided by.
fn boundary(head: &[u8]) -> Option<Vec<u8>> {
    let lower = head.to_ascii_lowercase();
    let kind = memmem::find(&lower, b"\ncontent-type:")?;
    let multi = memmem::find(&lower[kind..], b"multipart/")? + kind;
    let at = memmem::find(&lower[multi..], b"boundary=")? + multi + 9;
    let rest = &head[at..];
    let word = match rest.strip_prefix(b"\"") {
        Some(q) => &q[..memchr::memchr(b'"', q)?],
        None => rest
            .split(|c| c.is_ascii_whitespace() || *c == b';')
            .next()?,
    };
    (!word.is_empty() && word.len() <= 100).then(|| word.to_vec())
}

fn message(r: &mut Reader, p: u64) -> Option<u64> {
    let (body, head) = mail_head(r, p)?;
    if let Some(b) = boundary(&head) {
        let last = [b"\n--", &b[..], b"--"].concat();
        let end = r.search(body.saturating_sub(1), &last, p + 256 * MB)? + last.len() as u64;
        return Some(r.after_breaks(end));
    }
    // One plain text: it ends where text ends.
    let end = r.text_end(body, body + 32 * MB);
    (end > body && end < body + 32 * MB).then_some(end)
}

fn mailbox(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let b = r.peek(0, 256);
    let line = &b[..memchr::memchr(b'\n', b)?];
    // `From someone Thu Dec 24 09:00:00 2026`
    if line.iter().filter(|c| **c == b':').count() < 2 || line.contains(&0) {
        return None;
    }
    let start = line.len() as u64 + 1;
    mail_head(&mut r, start)?;
    Some(r.text_end(start, 64 * GB))
}

// ---------------------------------------------------------------- books

fn kindle(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let count = be16(r.full(76, 2)?, 0);
    if count < 2 {
        return None;
    }
    let list = r.full(78, count as usize * 8)?.to_vec();
    let mut before = 0;
    for e in list.as_chunks::<8>().0 {
        let at = be32(e, 0);
        if at <= before {
            return None;
        }
        before = at;
    }
    // Books close with a record that holds only this mark.
    (r.full(before, 4)? == b"\xE9\x8E\r\n").then_some(before + 4)
}

// ---------------------------------------------------------------- design

fn indesign(src: &dyn BlockSource, off: u64) -> Option<u64> {
    const START: &[u8] = b"\xDE\x39\x39\x79\x51\x88\x4B\x6C\x8E\x63\xEE\xF8\xAE\xE0\xDD\x38";
    let mut r = Reader::new(src, off);
    // Two descriptions of the file; the one with the higher number counts.
    let mut best = (0, 0);
    for at in [0, 4096] {
        let h = r.full(at, 288)?;
        if h.starts_with(b"\x06\x06\xED\xF5") {
            best = best.max((le64(h, 264), le32(h, 280)));
        }
    }
    let mut p = best.1.checked_mul(4096).filter(|p| *p >= 8192)?;
    // Previews and other parts follow, each between a start and an end.
    while let Some(h) = r.full(p, 32) {
        if !h.starts_with(START) {
            break;
        }
        p += 64 + le32(h, 24);
    }
    // It is written in whole pages.
    Some(p.next_multiple_of(4096))
}

fn blender(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let h = r.full(0, 17)?.to_vec();
    // Up to version 4 the header is `BLENDER-v405`, from 5 `BLENDER17-01v0500`.
    let (mut p, head, size_at) = match (h[7], h[8]) {
        (b'_', b'v') => (12, 20, 4),
        (b'-', b'v') => (12, 24, 4),
        (b'1', b'7') if &h[9..13] == b"-01v" => (17, 32, 16),
        _ => return None,
    };
    if !h[p as usize - 3..p as usize].iter().all(u8::is_ascii_digit) {
        return None;
    }
    loop {
        let b = r.full(p, head)?;
        let n = if head == 32 {
            le64(b, size_at)
        } else {
            le32(b, size_at)
        };
        let last = &b[..4] == b"ENDB";
        if !b[0].is_ascii_alphanumeric() {
            return None;
        }
        p = p.checked_add(head as u64)?.checked_add(n)?;
        if last {
            return Some(p);
        }
        if p > r.left {
            return None;
        }
    }
}

fn fbx(src: &dyn BlockSource, off: u64) -> Option<u64> {
    const LAST: &[u8] = b"\xF8\x5A\x8C\x6A\xDE\xF5\xD9\x7E\xEC\xE9\x0C\xE3\x75\x8F\x29\x0B";
    let mut r = Reader::new(src, off);
    let wide = le32(r.full(23, 4)?, 0) >= 7500;
    let mut p = 27;
    loop {
        let b = r.full(p, 8)?;
        let next = if wide { le64(b, 0) } else { le32(b, 0) };
        if next == 0 {
            break;
        }
        if next <= p || next > r.left {
            return None;
        }
        p = next;
    }
    r.search(p, LAST, p + 512).map(|e| e + 16)
}

// ---------------------------------------------------------------- fonts

fn font(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let h = r.full(0, 48)?.to_vec();
    if h.starts_with(b"wOF") {
        let kind = &h[4..8];
        let known = matches!(kind, [0, 1, 0, 0] | b"OTTO" | b"true" | b"ttcf");
        return (known && be16(&h, 14) == 0 && be16(&h, 12) > 0).then(|| be32(&h, 8));
    }
    let mut starts = vec![0];
    if h.starts_with(b"ttcf") {
        let n = be32(&h, 8);
        if !(1..=256).contains(&n) {
            return None;
        }
        let b = r.full(12, n as usize * 4)?;
        starts = b.as_chunks::<4>().0.iter().map(|c| be32(c, 0)).collect();
    }
    let mut end = 0;
    for s in starts {
        let n = be16(r.full(s, 12)?, 4);
        if !(4..=64).contains(&n) {
            return None;
        }
        let mut head = false;
        for e in r
            .full(s + 12, n as usize * 16)?
            .to_vec()
            .as_chunks::<16>()
            .0
        {
            if !e[..4].iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
                return None;
            }
            head |= matches!(&e[..4], b"head" | b"bhed");
            end = end.max(be32(e, 8) + be32(e, 12));
        }
        // In a collection the last list of parts may come after them.
        end = end.max(s + 12 + n * 16);
        if !head {
            return None;
        }
    }
    // Each part is filled up to four bytes, usually the last one too.
    let full = end.next_multiple_of(4);
    let zeros = r.peek(end, (full - end) as usize);
    Some(
        if zeros.len() as u64 == full - end && zeros.iter().all(|b| *b == 0) {
            full
        } else {
            end
        },
    )
}

#[cfg(test)]
mod tests {
    use crate::kind::tests::check;

    #[test]
    fn tagged_text() {
        check(
            b"<!DOCTYPE html>\n<html lang=\"en\"><head></head><body>x</body></html>\n",
            "html",
        );
        check(b"<HTML><BODY>x</BODY></HTML>\r\n", "html");
        check(
            b"<?xml version=\"1.0\"?>\n<!-- a > b -->\n<!DOCTYPE svg PUBLIC \"x\" \"y\" [ <!ENTITY a \"b\"> ]>\n<svg width=\"1\"><svg x=\"1\"/><svg><g/></svg></svg>\n",
            "svg",
        );
        check(b"<svg:svg xmlns:svg=\"x\"><svg:g/></svg:svg>", "svg");
        check(b"<?xml version='1.0'?><gpx><trk/></gpx>\n", "gpx");
        check(
            b"<?xml version='1.0'?><kml xmlns='a'><Document/></kml>",
            "kml",
        );
        check(
            b"<?xml version='1.0'?><TrainingCenterDatabase></TrainingCenterDatabase>",
            "tcx",
        );
        check(
            b"\xEF\xBB\xBF<?xml version='1.0'?><FictionBook><body/></FictionBook>",
            "fb2",
        );
        check(b"<mxfile><diagram/></mxfile>\n", "drawio");
        // Settings and the like are not worth keeping.
        assert!(
            crate::scan_bytes(b"<?xml version='1.0'?><config><svg/></config>\0", 512).is_empty()
        );
    }

    #[test]
    fn mail() {
        check(
            b"Return-Path: <a@b.c>\r\nFrom: a@b.c\r\nSubject: x\r\nContent-Type: multipart/mixed;\r\n boundary=\"=_x\"\r\n\r\n--=_x\r\n\r\ntext\r\n--=_x--\r\n",
            "eml",
        );
        check(b"From: a@b.c\nDate: today\n\nHello there.\n", "eml");
        check(
            b"From - Thu Dec 24 09:00:00 2026\nFrom: a@b.c\nSubject: x\n\nHello.\n\nFrom - Thu Dec 24 10:00:00 2026\nFrom: b@b.c\nSubject: y\n\nBye.\n",
            "mbox",
        );
        assert!(
            crate::scan_bytes(b"From: here on it is only text.\nAnd more.\n\n\0", 512).is_empty()
        );
    }

    #[test]
    fn books() {
        let mut b = vec![0; 78 + 3 * 8 + 2];
        b[..4].copy_from_slice(b"Book");
        b[60..68].copy_from_slice(b"BOOKMOBI");
        b[77] = 3;
        for (i, at) in [104u32, 300, 500].iter().enumerate() {
            b[78 + i * 8..82 + i * 8].copy_from_slice(&at.to_be_bytes());
        }
        b.resize(500, 1);
        b.extend(b"\xE9\x8E\r\n");
        b[104 + 36..104 + 40].copy_from_slice(&6u32.to_be_bytes());
        check(&b, "mobi");
        b[104 + 39] = 8;
        check(&b, "azw3");
        let mut d = b"AT&TFORM\0\0\0\x64DJVUINFO".to_vec();
        d.resize(112, 2);
        check(&d, "djvu");
        let mut o = vec![1; 2048];
        o[..16]
            .copy_from_slice(b"\xE4\x52\x5C\x7B\x8C\xD8\xA7\x4D\xAE\xB1\x53\x78\xD0\x29\x96\xD3");
        o[196..204].copy_from_slice(&2048u64.to_le_bytes());
        check(&o, "one");
    }

    #[test]
    fn design() {
        check(
            b"  0\r\nSECTION\r\n  2\r\nENTITIES\r\n  0\r\nENDSEC\r\n  0\r\nEOF\r\n",
            "dxf",
        );
        check(
            b"ISO-10303-21;\nHEADER;\nENDSEC;\nEND-ISO-10303-21;\n",
            "step",
        );
        check(
            b"solid a\n facet normal 0 0 1\n endfacet\nendsolid a\n",
            "stl",
        );
        let mut b = b"BLENDER-v405REND".to_vec();
        b.extend(8u32.to_le_bytes());
        b.extend([0; 16]);
        b.extend([1; 8]);
        b.extend(b"ENDB");
        b.extend([0; 20]);
        check(&b, "blend");
        let mut b = b"BLENDER17-01v0500DATA".to_vec();
        b.extend([0; 12]);
        b.extend(8u64.to_le_bytes());
        b.extend([0; 8]);
        b.extend([1; 8]);
        b.extend(b"ENDB");
        b.extend([0; 28]);
        check(&b, "blend");
        let mut f = b"Kaydara FBX Binary  \0\x1A\0".to_vec();
        f.extend(7400u32.to_le_bytes());
        f.extend(60u32.to_le_bytes());
        f.resize(60, 1);
        f.extend([0; 200]);
        f.extend(b"\xF8\x5A\x8C\x6A\xDE\xF5\xD9\x7E\xEC\xE9\x0C\xE3\x75\x8F\x29\x0B");
        check(&f, "fbx");
        let mut g = b"glTF\x02\0\0\0\x40\0\0\0\x2C\0\0\0JSON".to_vec();
        g.resize(64, b' ');
        check(&g, "glb");
        let mut d = vec![0; 3 * 4096];
        for at in [0, 4096] {
            d[at..at + 16].copy_from_slice(
                b"\x06\x06\xED\xF5\xD8\x1D\x46\xE5\xBD\x31\xEF\xE7\xFE\x74\xB7\x1D",
            );
            d[at + 264] = 1 + (at > 0) as u8;
            d[at + 280] = 2 + (at > 0) as u8;
        }
        let mut part = b"\xDE\x39\x39\x79\x51\x88\x4B\x6C\x8E\x63\xEE\xF8\xAE\xE0\xDD\x38".to_vec();
        part.extend([0; 8]);
        part.extend(10u32.to_le_bytes());
        part.extend([0; 4]);
        part.extend([5; 10]);
        part.extend([6; 32]);
        d.extend(part);
        d.resize(4 * 4096, 0);
        check(&d, "indd");
    }

    #[test]
    fn fonts() {
        let mut f = b"\0\x01\0\0\0\x04\0\0\0\0\0\0".to_vec();
        for (i, t) in [b"cmap", b"glyf", b"head", b"name"].iter().enumerate() {
            f.extend(*t);
            f.extend([0; 4]);
            f.extend((76 + i as u32 * 20).to_be_bytes());
            f.extend(18u32.to_be_bytes());
        }
        f.resize(76 + 80, 0);
        for i in 0..4 {
            f[76 + i * 20..94 + i * 20].fill(9);
        }
        check(&f, "ttf");
        f[..4].copy_from_slice(b"OTTO");
        check(&f, "otf");
        let mut w = b"wOFF\0\x01\0\0\0\0\0\x64\0\x02\0\0".to_vec();
        w.resize(100, 4);
        check(&w, "woff");
    }
}
