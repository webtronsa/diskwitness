//! A small read-only SQLite reader: tables only, plus the write-ahead log,
//! where a browser's latest history often still is. Damaged databases give
//! the rows that can be read; nothing is ever written.

use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob,
}

impl Value {
    pub fn int(&self) -> i64 {
        match self {
            Value::Int(i) => *i,
            Value::Real(f) => *f as i64,
            _ => 0,
        }
    }
    pub fn real(&self) -> f64 {
        match self {
            Value::Int(i) => *i as f64,
            Value::Real(f) => *f,
            _ => 0.0,
        }
    }
    pub fn text(&self) -> &str {
        match self {
            Value::Text(t) => t,
            _ => "",
        }
    }
}

struct Table {
    root: u32,
    columns: Vec<String>,
    /// Column that is an alias for the row number (stored as NULL).
    row_id: Option<usize>,
}

pub struct Db {
    main: Vec<u8>,
    wal: Vec<u8>,
    /// Page number → where its newest committed copy is in the log.
    newer: HashMap<u32, usize>,
    page: usize,
    usable: usize,
    encoding: u32,
    tables: HashMap<String, Table>,
}

const MAX_ROWS: usize = 2_000_000;

fn be16(b: &[u8], o: usize) -> Option<usize> {
    Some(u16::from_be_bytes(b.get(o..o + 2)?.try_into().ok()?) as usize)
}
fn be32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn varint(b: &[u8], o: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for i in 0..9 {
        let x = *b.get(*o)?;
        *o += 1;
        if i == 8 {
            return Some(v << 8 | x as u64);
        }
        v = v << 7 | (x & 0x7F) as u64;
        if x < 0x80 {
            break;
        }
    }
    Some(v)
}

impl Db {
    pub fn open(main: Vec<u8>, wal: Option<Vec<u8>>) -> Option<Self> {
        if !main.starts_with(b"SQLite format 3\0") || main.len() < 512 {
            return None;
        }
        let page = match be16(&main, 16)? {
            1 => 65536,
            n if n >= 512 && n.is_power_of_two() => n,
            _ => return None,
        };
        let mut db = Db {
            usable: page.checked_sub(main[20] as usize).filter(|&u| u >= 480)?,
            encoding: be32(&main, 56)?,
            wal: wal.unwrap_or_default(),
            main,
            newer: HashMap::new(),
            page,
            tables: HashMap::new(),
        };
        db.read_log();
        let mut found = Vec::new();
        db.walk(1, &mut |_, r| {
            if r.len() >= 5 && r[0].text() == "table" {
                found.push((r[1].text().to_string(), r[3].int(), r[4].text().to_string()));
            }
        });
        for (name, root, sql) in found {
            let (columns, row_id) = columns(&sql);
            if let Ok(root) = u32::try_from(root) {
                db.tables.insert(
                    name,
                    Table {
                        root,
                        columns,
                        row_id,
                    },
                );
            }
        }
        Some(db)
    }

    /// Frames of the current log generation, up to the last commit.
    fn read_log(&mut self) {
        let w = &self.wal;
        let magic = be32(w, 0).unwrap_or(0);
        if magic & !1 != 0x377F_0682 || be32(w, 8) != Some(self.page as u32) {
            return;
        }
        let salt = &w[16..24];
        let mut pending = Vec::new();
        for at in (32..w.len()).step_by(self.page + 24) {
            let Some(h) = w.get(at..at + 24).filter(|h| &h[8..16] == salt) else {
                break;
            };
            if at + 24 + self.page > w.len() {
                break;
            }
            pending.push((be32(h, 0).unwrap(), at + 24));
            if be32(h, 4) != Some(0) {
                self.newer.extend(pending.drain(..));
            }
        }
    }

    fn page(&self, n: u32) -> Option<&[u8]> {
        if let Some(&at) = self.newer.get(&n) {
            return self.wal.get(at..at + self.page);
        }
        let at = (n as usize).checked_sub(1)?.checked_mul(self.page)?;
        self.main.get(at..at + self.page)
    }

    fn walk(&self, root: u32, f: &mut dyn FnMut(i64, Vec<Value>)) {
        let mut todo = vec![root];
        let mut seen = HashSet::new();
        let mut rows = 0;
        while let Some(n) = todo.pop() {
            if !seen.insert(n) || rows > MAX_ROWS {
                continue;
            }
            let Some(p) = self.page(n) else { continue };
            let h = if n == 1 { 100 } else { 0 };
            let cells = be16(p, h + 3).unwrap_or(0);
            match p[h] {
                0x05 => {
                    let mut next = Vec::new();
                    for i in 0..cells {
                        if let Some(c) = be16(p, h + 12 + i * 2).and_then(|o| be32(p, o)) {
                            next.push(c);
                        }
                    }
                    next.extend(be32(p, h + 8));
                    todo.extend(next.into_iter().rev());
                }
                0x0D => {
                    for i in 0..cells {
                        if let Some((id, r)) = be16(p, h + 8 + i * 2).and_then(|o| self.cell(p, o))
                        {
                            rows += 1;
                            f(id, r);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn cell(&self, p: &[u8], mut o: usize) -> Option<(i64, Vec<Value>)> {
        let size = varint(p, &mut o)? as usize;
        let id = varint(p, &mut o)? as i64;
        if size > 64 << 20 {
            return None;
        }
        let u = self.usable;
        let local = if size <= u - 35 {
            size
        } else {
            let m = (u - 12) * 32 / 255 - 23;
            let k = m + (size - m) % (u - 4);
            if k <= u - 35 {
                k
            } else {
                m
            }
        };
        let mut data = p.get(o..o + local)?.to_vec();
        if local < size {
            let mut next = be32(p, o + local)?;
            while data.len() < size && next != 0 {
                let q = self.page(next)?;
                let n = (size - data.len()).min(u - 4);
                data.extend_from_slice(&q[4..4 + n]);
                next = be32(q, 0)?;
            }
        }
        Some((id, self.record(&data)?))
    }

    fn record(&self, d: &[u8]) -> Option<Vec<Value>> {
        let mut h = 0;
        let end = varint(d, &mut h)? as usize;
        let mut at = end;
        let mut out = Vec::new();
        while h < end {
            let t = varint(d, &mut h)?;
            let n = match t {
                0 | 8 | 9 => 0,
                1..=4 => t as usize,
                5 => 6,
                6 | 7 => 8,
                10 | 11 => return None,
                _ => ((t - 12) / 2) as usize,
            };
            let b = d.get(at..at.checked_add(n)?)?;
            at += n;
            out.push(match t {
                0 => Value::Null,
                8 => Value::Int(0),
                9 => Value::Int(1),
                7 => Value::Real(f64::from_be_bytes(b.try_into().ok()?)),
                1..=6 => {
                    let first = if b[0] & 0x80 != 0 { -1i64 } else { 0 };
                    Value::Int(b.iter().fold(first, |v, &x| v << 8 | x as i64))
                }
                _ if t % 2 == 0 => Value::Blob,
                _ => Value::Text(match self.encoding {
                    2 | 3 => {
                        let u: Vec<u16> = b
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|c| {
                                if self.encoding == 2 {
                                    u16::from_le_bytes(*c)
                                } else {
                                    u16::from_be_bytes(*c)
                                }
                            })
                            .collect();
                        String::from_utf16_lossy(&u)
                    }
                    _ => String::from_utf8_lossy(b).into_owned(),
                }),
            });
        }
        Some(out)
    }

    pub fn has(&self, table: &str) -> bool {
        self.tables.contains_key(table)
    }

    /// The named columns of every row. Columns the table lacks are NULL, since
    /// browsers add and drop them between versions.
    pub fn rows<const N: usize>(&self, table: &str, want: [&str; N]) -> Vec<[Value; N]> {
        let Some(t) = self.tables.get(table) else {
            return vec![];
        };
        let at = want.map(|w| t.columns.iter().position(|c| c.eq_ignore_ascii_case(w)));
        let mut out = Vec::new();
        self.walk(t.root, &mut |id, r| {
            out.push(at.map(|i| match i {
                Some(i) if Some(i) == t.row_id => Value::Int(id),
                Some(i) => r.get(i).cloned().unwrap_or(Value::Null),
                None => Value::Null,
            }));
        });
        out
    }
}

/// Column names from a CREATE TABLE statement, and which one is the row number.
fn columns(sql: &str) -> (Vec<String>, Option<usize>) {
    let mut names = Vec::new();
    let mut row_id = None;
    let body = match (sql.find('('), sql.rfind(')')) {
        (Some(a), Some(b)) if a < b => &sql[a + 1..b],
        _ => return (names, None),
    };
    let mut parts = vec![String::new()];
    let (mut depth, mut quote) = (0, None);
    for c in body.chars() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'' | '`') => quote = Some(c),
            (None, '[') => quote = Some(']'),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            (None, ',') if depth == 0 => {
                parts.push(String::new());
                continue;
            }
            _ => {}
        }
        parts.last_mut().unwrap().push(c);
    }
    for p in parts {
        let p = p.trim();
        let name: String = match p.chars().next() {
            Some(q @ ('"' | '`' | '\'')) => p[1..].split(q).next().unwrap_or("").into(),
            Some('[') => p[1..].split(']').next().unwrap_or("").into(),
            _ => p.split_whitespace().next().unwrap_or("").into(),
        };
        let upper = p.to_ascii_uppercase();
        let word = upper
            .split(|c: char| !c.is_ascii_alphabetic())
            .next()
            .unwrap_or("");
        if name.is_empty()
            || matches!(
                word,
                "PRIMARY" | "UNIQUE" | "CHECK" | "FOREIGN" | "CONSTRAINT"
            )
        {
            continue;
        }
        let rest: Vec<&str> = upper.split_whitespace().skip(1).collect();
        if rest.starts_with(&["INTEGER", "PRIMARY", "KEY"]) {
            row_id = Some(names.len());
        }
        names.push(name);
    }
    (names, row_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_names() {
        let (c, id) = columns("CREATE TABLE urls(id INTEGER PRIMARY KEY AUTOINCREMENT,url LONGVARCHAR,\"odd, name\" TEXT DEFAULT ('a,b'),PRIMARY KEY(a,b))");
        assert_eq!(c, ["id", "url", "odd, name"]);
        assert_eq!(id, Some(0));
    }

    #[test]
    fn varints() {
        let mut o = 0;
        assert_eq!(varint(&[0x81, 0x00], &mut o), Some(128));
        assert_eq!(o, 2);
        assert_eq!(varint(&[0xFF; 9], &mut 0), Some(u64::MAX));
        assert_eq!(varint(&[0x80], &mut 0), None);
    }

    #[test]
    fn garbage_does_not_panic() {
        let mut b = b"SQLite format 3\0".to_vec();
        b.extend([0x02, 0x00]);
        b.resize(4096, 0x0D);
        b[20] = 0;
        let db = Db::open(b, Some(vec![0x37; 100])).unwrap();
        assert!(db.rows("urls", ["url"]).is_empty());
    }
}
