//! Text from PDF files. Objects are found by their own headers rather than by
//! the index at the end, so a recovered file that lost its end still opens.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;

/// Largest unpacked stream looked at.
const MAX_STREAM: u64 = 32 << 20;
const MAX_DEPTH: u32 = 40;

#[derive(Clone, Debug)]
enum Obj {
    Num(f64),
    Name(String),
    Text(Vec<u8>),
    List(Vec<Obj>),
    Dict(HashMap<String, Obj>),
    Ref(u32),
    /// A drawing command, or a word such as `true`.
    Word(Vec<u8>),
}

impl Obj {
    fn get(&self, key: &str) -> Option<&Obj> {
        match self {
            Obj::Dict(d) => d.get(key),
            _ => None,
        }
    }
    fn name(&self) -> &str {
        match self {
            Obj::Name(n) => n,
            _ => "",
        }
    }
    fn num(&self) -> Option<f64> {
        match self {
            Obj::Num(n) => Some(*n),
            _ => None,
        }
    }
}

fn blank(c: u8) -> bool {
    matches!(c, 0 | 9 | 10 | 12 | 13 | 32)
}
fn delimiter(c: u8) -> bool {
    b"()<>[]{}/%".contains(&c)
}
fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn peek(&self, n: usize) -> u8 {
        self.b.get(self.at + n).copied().unwrap_or(0)
    }

    fn skip_blanks(&mut self) {
        while let Some(&c) = self.b.get(self.at) {
            if c == b'%' {
                while self.at < self.b.len() && !matches!(self.b[self.at], 10 | 13) {
                    self.at += 1;
                }
            } else if blank(c) {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    /// The next value; `None` at the end or at a closing bracket.
    fn next(&mut self, depth: u32) -> Option<Obj> {
        self.skip_blanks();
        let c = *self.b.get(self.at)?;
        if depth > MAX_DEPTH {
            return None;
        }
        match c {
            b'/' => {
                self.at += 1;
                let mut n = Vec::new();
                while let Some(&c) = self.b.get(self.at) {
                    if blank(c) || delimiter(c) {
                        break;
                    }
                    self.at += 1;
                    match (c, hex(self.peek(0)), hex(self.peek(1))) {
                        (b'#', Some(a), Some(b)) => {
                            n.push(a << 4 | b);
                            self.at += 2;
                        }
                        _ => n.push(c),
                    }
                }
                Some(Obj::Name(String::from_utf8_lossy(&n).into_owned()))
            }
            b'(' => Some(Obj::Text(self.text())),
            b'<' if self.peek(1) == b'<' => {
                self.at += 2;
                let mut d = HashMap::new();
                while let Some(k) = self.next(depth + 1) {
                    let Obj::Name(k) = k else { continue };
                    let Some(v) = self.next(depth + 1) else { break };
                    d.insert(k, v);
                }
                if self.peek(0) == b'>' {
                    self.at += 2;
                }
                Some(Obj::Dict(d))
            }
            b'<' => {
                self.at += 1;
                let mut digits = Vec::new();
                while let Some(&c) = self.b.get(self.at) {
                    self.at += 1;
                    if c == b'>' {
                        break;
                    }
                    digits.extend(hex(c));
                }
                if digits.len() % 2 == 1 {
                    digits.push(0);
                }
                let pairs = digits.as_chunks::<2>().0;
                Some(Obj::Text(pairs.iter().map(|p| p[0] << 4 | p[1]).collect()))
            }
            b'[' => {
                self.at += 1;
                let mut l = Vec::new();
                while let Some(v) = self.next(depth + 1) {
                    l.push(v);
                }
                if self.peek(0) == b']' {
                    self.at += 1;
                }
                Some(Obj::List(l))
            }
            b']' | b'>' if depth > 0 => None,
            b')' | b']' | b'>' | b'{' | b'}' => {
                self.at += 1;
                Some(Obj::Word(vec![c]))
            }
            _ => {
                let start = self.at;
                while self.at < self.b.len()
                    && !blank(self.b[self.at])
                    && !delimiter(self.b[self.at])
                {
                    self.at += 1;
                }
                let w = &self.b[start..self.at];
                let Some(n) = std::str::from_utf8(w).ok().and_then(|s| s.parse().ok()) else {
                    return Some(Obj::Word(w.to_vec()));
                };
                // "12 0 R" points to object 12.
                if w.iter().all(u8::is_ascii_digit) {
                    let mut o = self.at;
                    let from = o;
                    while o < self.b.len() && (blank(self.b[o]) || self.b[o].is_ascii_digit()) {
                        o += 1;
                        if o - from > 12 {
                            break;
                        }
                    }
                    let end = self.b.get(o + 1).is_none_or(|&c| blank(c) || delimiter(c));
                    if o > from + 2 && self.b.get(o) == Some(&b'R') && end {
                        self.at = o + 1;
                        return Some(Obj::Ref(n as u32));
                    }
                }
                Some(Obj::Num(n))
            }
        }
    }

    fn text(&mut self) -> Vec<u8> {
        let (mut out, mut open) = (Vec::new(), 1);
        self.at += 1;
        while let Some(&c) = self.b.get(self.at) {
            self.at += 1;
            match c {
                b'(' => open += 1,
                b')' => {
                    open -= 1;
                    if open == 0 {
                        break;
                    }
                }
                b'\\' => {
                    let e = self.peek(0);
                    self.at += 1;
                    match e {
                        b'n' | b'r' | b't' => out.push(b' '),
                        b'b' | b'f' => {}
                        b'0'..=b'7' => {
                            let mut v = (e - b'0') as u32;
                            for _ in 0..2 {
                                let d = self.peek(0);
                                if !(b'0'..=b'7').contains(&d) {
                                    break;
                                }
                                v = v * 8 + (d - b'0') as u32;
                                self.at += 1;
                            }
                            out.push(v as u8);
                        }
                        // A line continued on the next one.
                        13 if self.peek(0) == 10 => self.at += 1,
                        10 | 13 => {}
                        _ => out.push(e),
                    }
                    continue;
                }
                _ => {}
            }
            out.push(c);
        }
        out
    }
}

fn find(b: &[u8], what: &[u8], from: usize) -> Option<usize> {
    b.get(from..)?
        .windows(what.len())
        .position(|w| w == what)
        .map(|p| from + p)
}

struct Pdf<'a> {
    data: &'a [u8],
    /// By number: the value, and where its stream starts.
    objects: BTreeMap<u32, (Obj, Option<usize>)>,
}

impl<'a> Pdf<'a> {
    fn open(data: &'a [u8]) -> Self {
        let mut p = Pdf {
            data,
            objects: BTreeMap::new(),
        };
        let mut at = 0;
        while let Some(o) = find(data, b"obj", at) {
            at = o + 3;
            // "12 0 obj", read backwards.
            let digits = |mut e: usize| {
                while e > 0 && blank(data[e - 1]) {
                    e -= 1;
                }
                let mut s = e;
                while s > 0 && e - s < 10 && data[s - 1].is_ascii_digit() {
                    s -= 1;
                }
                (s < e).then_some((s, e))
            };
            let Some((n0, n1)) = digits(o).and_then(|(s, _)| digits(s)) else {
                continue;
            };
            let Some(n) = std::str::from_utf8(&data[n0..n1])
                .ok()
                .and_then(|s| s.parse().ok())
            else {
                continue;
            };
            let mut r = Reader { b: data, at };
            let Some(v) = r.next(0) else { break };
            r.skip_blanks();
            at = r.at.max(at);
            let mut stream = None;
            if data[r.at.min(data.len())..].starts_with(b"stream") {
                let mut s = r.at + 6;
                s += (data.get(s) == Some(&13)) as usize;
                s += (data.get(s) == Some(&10)) as usize;
                stream = Some(s);
                at = find(data, b"endstream", s).unwrap_or(data.len());
            }
            p.objects.insert(n, (v, stream));
        }
        // Many objects are packed together in streams.
        let packs: Vec<u32> = p
            .objects
            .iter()
            .filter(|(_, o)| o.0.get("Type").is_some_and(|t| t.name() == "ObjStm"))
            .map(|(n, _)| *n)
            .collect();
        for n in packs {
            let Some(b) = p.stream(n) else { continue };
            let first = p.objects[&n].0.get("First").and_then(Obj::num);
            let first = first.unwrap_or(0.0) as usize;
            let mut head = Reader {
                b: &b[..first.min(b.len())],
                at: 0,
            };
            while let (Some(Obj::Num(n)), Some(Obj::Num(o))) = (head.next(0), head.next(0)) {
                let mut r = Reader {
                    b: &b,
                    at: first.saturating_add(o as usize),
                };
                if let Some(v) = r.next(0) {
                    p.objects.entry(n as u32).or_insert((v, None));
                }
            }
        }
        p
    }

    fn follow<'b>(&'b self, mut o: &'b Obj) -> &'b Obj {
        for _ in 0..8 {
            let Obj::Ref(n) = o else { break };
            let Some(v) = self.objects.get(n) else { break };
            o = &v.0;
        }
        o
    }

    fn get<'b>(&'b self, o: &'b Obj, key: &str) -> Option<&'b Obj> {
        self.follow(o).get(key).map(|v| self.follow(v))
    }

    /// Contents of a stream, as far as they can be unpacked.
    fn stream(&self, n: u32) -> Option<Vec<u8>> {
        let (dict, start) = self.objects.get(&n)?;
        let start = (*start)?;
        let end = match self.get(dict, "Length").and_then(Obj::num) {
            // Trusted only if the end is where it says.
            Some(l)
                if find(self.data, b"endstream", start + l as usize)
                    .is_some_and(|e| e <= start + l as usize + 4) =>
            {
                start + l as usize
            }
            _ => find(self.data, b"endstream", start).unwrap_or(self.data.len()),
        };
        let mut b = self.data.get(start..end)?.to_vec();
        let filters = match self.get(dict, "Filter") {
            Some(Obj::List(l)) => l.clone(),
            Some(f) => vec![f.clone()],
            None => vec![],
        };
        for f in filters {
            b = match self.follow(&f).name() {
                "FlateDecode" | "Fl" => {
                    let mut out = Vec::new();
                    // Keeps what came out before any damage.
                    let _ = flate2::read::ZlibDecoder::new(&b[..])
                        .take(MAX_STREAM)
                        .read_to_end(&mut out);
                    out
                }
                "ASCII85Decode" | "A85" => ascii85(&b),
                "ASCIIHexDecode" | "AHx" => {
                    let d: Vec<u8> = b.iter().filter_map(|c| hex(*c)).collect();
                    d.as_chunks::<2>()
                        .0
                        .iter()
                        .map(|p| p[0] << 4 | p[1])
                        .collect()
                }
                _ => return None,
            };
        }
        Some(b)
    }

    /// Pages in reading order, with the resources they take over from above.
    fn pages(&self) -> Vec<(u32, Option<Obj>)> {
        let is = |o: &Obj, t: &str| o.get("Type").is_some_and(|x| x.name() == t);
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        let mut todo: Vec<(u32, Option<Obj>, u32)> = self
            .objects
            .values()
            .filter(|o| is(&o.0, "Catalog"))
            .filter_map(|o| match o.0.get("Pages") {
                Some(Obj::Ref(n)) => Some((*n, None, 0)),
                _ => None,
            })
            .collect();
        while let Some((n, above, depth)) = todo.pop() {
            let Some((o, _)) = self.objects.get(&n) else {
                continue;
            };
            if depth > MAX_DEPTH || !seen.insert(n) {
                continue;
            }
            let res = o.get("Resources").cloned().or(above);
            if let Some(Obj::List(kids)) = self.get(o, "Kids") {
                for k in kids.iter().rev() {
                    if let Obj::Ref(k) = k {
                        todo.push((*k, res.clone(), depth + 1));
                    }
                }
            } else {
                out.push((n, res));
            }
        }
        // Pages whose way from the start is lost.
        for (n, (o, _)) in &self.objects {
            if is(o, "Page") && !seen.contains(n) {
                let above = o
                    .get("Parent")
                    .and_then(|p| self.follow(p).get("Resources"));
                out.push((*n, o.get("Resources").or(above).cloned()));
            }
        }
        out
    }

    fn font(&self, f: &Obj) -> Font {
        let mut font = Font {
            wide: self.get(f, "Subtype").is_some_and(|s| s.name() == "Type0"),
            map: HashMap::new(),
        };
        if let Some(Obj::Ref(n)) = self.follow(f).get("ToUnicode") {
            if let Some(b) = self.stream(*n) {
                font.read_map(&b);
            }
        }
        if let (true, Some(Obj::List(l))) = (
            font.map.is_empty(),
            self.get(f, "Encoding")
                .and_then(|e| self.get(e, "Differences")),
        ) {
            let mut code = 0;
            for x in l {
                match x {
                    Obj::Num(n) => code = *n as u32,
                    Obj::Name(n) => {
                        if let Some(s) = glyph(n) {
                            font.map.insert(code, s);
                        }
                        code += 1;
                    }
                    _ => {}
                }
            }
        }
        font
    }

    fn page(&self, n: u32, res: Option<&Obj>, limit: usize, out: &mut String) {
        let Some((page, _)) = self.objects.get(&n) else {
            return;
        };
        let refs: Vec<u32> = match page.get("Contents") {
            Some(Obj::Ref(n)) => match self.follow(&Obj::Ref(*n)) {
                Obj::List(l) => l.iter().filter_map(as_ref).collect(),
                _ => vec![*n],
            },
            Some(Obj::List(l)) => l.iter().filter_map(as_ref).collect(),
            _ => vec![],
        };
        let mut b = Vec::new();
        for r in refs {
            b.extend(self.stream(r).unwrap_or_default());
            b.push(b'\n');
        }
        self.draw(&b, res, limit, out, 0);
        out.push(' ');
    }

    /// Follow the drawing commands, keeping only the text.
    fn draw(&self, b: &[u8], res: Option<&Obj>, limit: usize, out: &mut String, depth: u32) {
        let mut r = Reader { b, at: 0 };
        let mut args: Vec<Obj> = Vec::new();
        let mut fonts: HashMap<String, Font> = HashMap::new();
        let mut font = Font::default();
        while let Some(o) = r.next(0) {
            let Obj::Word(w) = o else {
                args.push(o);
                if args.len() > 512 {
                    args.clear();
                }
                continue;
            };
            match &w[..] {
                b"Tf" => {
                    if let Some(Obj::Name(n)) = args.first() {
                        font = fonts
                            .entry(n.clone())
                            .or_insert_with(|| {
                                res.and_then(|r| self.get(r, "Font"))
                                    .and_then(|f| f.get(n))
                                    .map(|f| self.font(f))
                                    .unwrap_or_default()
                            })
                            .clone();
                    }
                }
                b"Tj" | b"'" | b"\"" => {
                    if w != b"Tj" {
                        out.push(' ');
                    }
                    if let Some(Obj::Text(t)) = args.last() {
                        font.write(t, out);
                    }
                }
                b"TJ" => {
                    if let Some(Obj::List(l)) = args.last() {
                        for x in l {
                            match x {
                                Obj::Text(t) => font.write(t, out),
                                // A wide gap stands for a space.
                                Obj::Num(n) if *n < -180.0 => out.push(' '),
                                _ => {}
                            }
                        }
                    }
                }
                b"Td" | b"TD" | b"T*" | b"Tm" | b"ET" => out.push(' '),
                // A drawing kept separately, used by this page.
                b"Do" if depth < 4 => {
                    if let (Some(Obj::Name(n)), Some(all)) =
                        (args.last(), res.and_then(|r| self.get(r, "XObject")))
                    {
                        let form = |o: &Obj| o.get("Subtype").is_some_and(|s| s.name() == "Form");
                        if let Some(Obj::Ref(k)) = all.get(n) {
                            if let Some((x, _)) = self.objects.get(k).filter(|x| form(&x.0)) {
                                let inner = x.get("Resources").or(res);
                                let b = self.stream(*k).unwrap_or_default();
                                self.draw(&b, inner, limit, out, depth + 1);
                            }
                        }
                    }
                }
                // Pictures inside the commands.
                b"ID" => r.at = find(b, b"EI", r.at).map_or(b.len(), |p| p + 2),
                _ => {}
            }
            args.clear();
            if out.len() > limit {
                return;
            }
        }
    }
}

fn as_ref(o: &Obj) -> Option<u32> {
    match o {
        Obj::Ref(n) => Some(*n),
        _ => None,
    }
}

fn ascii85(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut v, mut n) = (0u32, 0);
    for &c in b {
        match c {
            b'z' if n == 0 => out.extend([0; 4]),
            b'!'..=b'u' => {
                v = v.wrapping_mul(85).wrapping_add((c - b'!') as u32);
                n += 1;
                if n == 5 {
                    out.extend(v.to_be_bytes());
                    (v, n) = (0, 0);
                }
            }
            b'~' => break,
            _ => {}
        }
    }
    if n > 1 {
        for _ in n..5 {
            v = v.wrapping_mul(85).wrapping_add(84);
        }
        out.extend(&v.to_be_bytes()[..n - 1]);
    }
    out
}

/// How a font's codes become letters.
#[derive(Clone, Default)]
struct Font {
    /// Codes take two bytes.
    wide: bool,
    map: HashMap<u32, String>,
}

impl Font {
    fn read_map(&mut self, b: &[u8]) {
        let code = |t: &[u8]| t.iter().take(4).fold(0, |a, &c| a << 8 | c as u32);
        let letters = |t: &[u8]| {
            let u: Vec<u16> = t
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            String::from_utf16_lossy(&u)
        };
        let mut r = Reader { b, at: 0 };
        let mut args: Vec<Obj> = Vec::new();
        while let Some(o) = r.next(0) {
            let Obj::Word(w) = o else {
                args.push(o);
                continue;
            };
            match &w[..] {
                b"endcodespacerange" => {
                    if let Some(Obj::Text(t)) = args.last() {
                        self.wide = t.len() == 2;
                    }
                }
                b"endbfchar" => {
                    for p in args.as_chunks::<2>().0 {
                        if let [Obj::Text(a), Obj::Text(t)] = p {
                            self.map.insert(code(a), letters(t));
                        }
                    }
                }
                b"endbfrange" => {
                    for p in args.as_chunks::<3>().0 {
                        let [Obj::Text(a), Obj::Text(z), to] = p else {
                            continue;
                        };
                        let (a, z) = (code(a), code(z).min(code(a).saturating_add(0xFFFF)));
                        match to {
                            Obj::Text(t) => {
                                let first = letters(t);
                                let mut c: Vec<char> = first.chars().collect();
                                let Some(last) = c.pop() else { continue };
                                for i in a..=z {
                                    let l = char::from_u32(last as u32 + (i - a));
                                    let s = c.iter().copied().chain(l).collect();
                                    self.map.insert(i, s);
                                }
                            }
                            Obj::List(l) => {
                                for (i, t) in (a..=z).zip(l) {
                                    if let Obj::Text(t) = t {
                                        self.map.insert(i, letters(t));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            args.clear();
        }
    }

    fn write(&self, t: &[u8], out: &mut String) {
        if self.wide {
            for c in t.as_chunks::<2>().0 {
                if let Some(s) = self.map.get(&(u16::from_be_bytes(*c) as u32)) {
                    out.push_str(s);
                }
            }
            return;
        }
        for &c in t {
            match self.map.get(&(c as u32)) {
                Some(s) => out.push_str(s),
                None => out.push(windows_letter(c)),
            }
        }
    }
}

fn windows_letter(c: u8) -> char {
    match c {
        0x80 => '€',
        0x82 | 0x91 | 0x92 => '\'',
        0x84 | 0x93 | 0x94 => '"',
        0x85 => '…',
        0x95 => '•',
        0x96 | 0x97 => '-',
        0..=31 | 0x7F..=0x9F => ' ',
        _ => c as char,
    }
}

/// Letter for the name a font gives it.
fn glyph(n: &str) -> Option<String> {
    let mut c = n.chars();
    if let (Some(x), None) = (c.next(), c.next()) {
        return Some(x.into());
    }
    let s = match n {
        "space" | "nbspace" => " ",
        "zero" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        "period" => ".",
        "comma" => ",",
        "colon" => ":",
        "semicolon" => ";",
        "hyphen" | "minus" | "endash" | "emdash" => "-",
        "slash" => "/",
        "parenleft" => "(",
        "parenright" => ")",
        "quotesingle" | "quoteright" | "quoteleft" => "'",
        "quotedbl" | "quotedblleft" | "quotedblright" => "\"",
        "percent" => "%",
        "ampersand" => "&",
        "at" => "@",
        "plus" => "+",
        "equal" => "=",
        "dollar" => "$",
        "underscore" => "_",
        "question" => "?",
        "exclam" => "!",
        "numbersign" => "#",
        "asterisk" => "*",
        "bullet" => "•",
        "fi" => "fi",
        "fl" => "fl",
        "ff" => "ff",
        "ffi" => "ffi",
        "eacute" => "é",
        "egrave" => "è",
        "ecircumflex" => "ê",
        "edieresis" => "ë",
        "adieresis" => "ä",
        "odieresis" => "ö",
        "udieresis" => "ü",
        "ocircumflex" => "ô",
        _ => {
            let h = n.strip_prefix("uni").or(n.strip_prefix('u'))?;
            return u32::from_str_radix(h, 16)
                .ok()
                .and_then(char::from_u32)
                .map(String::from);
        }
    };
    Some(s.into())
}

/// Up to about `limit` bytes of text.
pub fn text(data: &[u8], limit: usize) -> String {
    let mut out = String::new();
    if locked(data) {
        return out;
    }
    let p = Pdf::open(data);
    for (n, res) in p.pages() {
        p.page(n, res.as_ref(), limit, &mut out);
        if out.len() > limit {
            break;
        }
    }
    out
}

/// Encrypted, which most "do not copy" settings also do.
pub fn locked(data: &[u8]) -> bool {
    find(data, b"/Encrypt", 0).is_some()
}

/// Holds pictures, as scanned pages do.
pub fn pictures(data: &[u8]) -> bool {
    find(data, b"/DCTDecode", 0).is_some()
        || find(data, b"/CCITTFaxDecode", 0).is_some()
        || find(data, b"/JPXDecode", 0).is_some()
        || find(data, b"/JBIG2Decode", 0).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn packed(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    fn stream(n: u32, dict: &str, b: &[u8]) -> Vec<u8> {
        let b = packed(b);
        let mut v = format!(
            "{n} 0 obj\n<</Filter/FlateDecode/Length {}{dict}>>stream\r\n",
            b.len()
        )
        .into_bytes();
        v.extend(b);
        v.extend(b"\nendstream\nendobj\n");
        v
    }

    #[test]
    fn packed_objects_and_letter_maps() {
        let map = b"/CIDInit /ProcSet findresource begin 1 begincodespacerange <0000> <FFFF> endcodespacerange 2 beginbfchar <0003> <0020> <0010> <00660069> endbfchar 1 beginbfrange <0024> <0026> <0041> endbfrange";
        let inner = [
            "<</Type/Catalog/Pages 2 0 R>>",
            "<</Type/Pages/Kids[3 0 R]/Count 1/Resources<</Font<</F1 4 0 R/F2 7 0 R>>>>>>",
            "<</Type/Page/Parent 2 0 R/Contents 6 0 R>>",
            "<</Type/Font/Subtype/Type0/Encoding/Identity-H/ToUnicode 5 0 R>>",
            "<</Type/Font/Subtype/Type1/Encoding<</Differences[1/R/four/comma]>>>>",
        ];
        let (mut head, mut body) = (String::new(), String::new());
        for (n, s) in [1, 2, 3, 4, 7].iter().zip(inner) {
            head += &format!("{n} {} ", body.len());
            body += s;
            body += " ";
        }
        let mut f = b"%PDF-1.7\n".to_vec();
        f.extend(stream(
            8,
            &format!("/Type/ObjStm/N 5/First {}", head.len()),
            (head.clone() + &body).as_bytes(),
        ));
        f.extend(stream(5, "", map));
        let draw = b"q BT /F1 12 Tf 72 700 Td [<00240025> 20 <0026> -400 <0010>] TJ 0 -14 Td /F2 9 Tf (\\001\\002\\003 \\(net\\)) Tj ET Q";
        f.extend(stream(6, "", draw));
        let t = text(&f, 1000);
        assert_eq!(
            t.split_whitespace().collect::<Vec<_>>().join(" "),
            "ABC fi R4, (net)"
        );
        // Cut anywhere, nothing breaks.
        for n in 0..f.len() {
            text(&f[..n], 1000);
        }
        f.extend(b"trailer <</Encrypt 9 0 R>>");
        assert!(locked(&f) && text(&f, 1000).is_empty());
    }

    #[test]
    fn plain_objects_without_a_way_in() {
        let f =
            b"3 0 obj <</Type /Page /Resources <</Font <</A 9 0 R>> >> /Contents [4 0 R] >> endobj
9 0 obj <</Type /Font /Subtype /TrueType /Encoding /WinAnsiEncoding>> endobj
4 0 obj <</Length 999>> stream
BT /A 10 Tf (Invoice \\
7731) Tj T* (Total \x80 5) Tj ET
endstream";
        assert_eq!(
            text(f, 100)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            "Invoice 7731 Total € 5"
        );
        // Endless nesting and loops.
        text(&[b"1 0 obj ".as_slice(), &[b'['; 5000]].concat(), 100);
        text(
            b"1 0 obj <</Type/Catalog/Pages 2 0 R>> 2 0 obj <</Kids[2 0 R 1 0 R]>>",
            100,
        );
        assert_eq!(ascii85(b"87cURD]i,\"Ebo7~>"), b"Hello World");
    }
}
