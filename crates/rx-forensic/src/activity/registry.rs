//! A small read-only Windows registry hive reader. Changes still waiting in
//! the hive's log files (.LOG1, .LOG2) are not included.

use std::collections::HashSet;

pub struct Hive(Vec<u8>);

#[derive(Clone, Copy)]
pub struct Key<'a> {
    hive: &'a Hive,
    cell: &'a [u8],
}

pub struct RegValue {
    pub name: String,
    pub data: Vec<u8>,
}

impl RegValue {
    pub fn text(&self) -> String {
        utf16z(&self.data)
    }
}

/// UTF-16 text up to the first NUL.
pub fn utf16z(b: &[u8]) -> String {
    let u: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf16_lossy(&u)
}

pub fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
pub fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
pub fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

fn name(b: &[u8], ascii: bool) -> String {
    if ascii {
        b.iter().map(|&c| c as char).collect()
    } else {
        utf16z(b)
    }
}

impl Hive {
    pub fn open(data: Vec<u8>) -> Option<Self> {
        (data.len() >= 8192 && data.starts_with(b"regf")).then_some(Hive(data))
    }

    fn cell(&self, offset: u32) -> Option<&[u8]> {
        let at = 4096usize.checked_add(offset as usize)?;
        let size = (u32_at(&self.0, at)? as i32).unsigned_abs() as usize;
        self.0.get(at + 4..at.checked_add(size)?)
    }

    fn at(&self, offset: u32) -> Option<Key<'_>> {
        let cell = self.cell(offset)?;
        (cell.len() >= 76 && cell.starts_with(b"nk")).then_some(Key { hive: self, cell })
    }

    pub fn root(&self) -> Option<Key<'_>> {
        self.at(u32_at(&self.0, 36)?)
    }

    /// Look a key up by its `\`-separated path below the root.
    pub fn key(&self, path: &str) -> Option<Key<'_>> {
        self.root()?.key(path)
    }
}

impl<'a> Key<'a> {
    pub fn name(&self) -> String {
        let n = u16_at(self.cell, 72).unwrap_or(0) as usize;
        let ascii = u16_at(self.cell, 2).unwrap_or(0) & 0x20 != 0;
        name(self.cell.get(76..76 + n).unwrap_or(&[]), ascii)
    }

    /// When the key was last changed (FILETIME).
    pub fn changed(&self) -> u64 {
        u64_at(self.cell, 4).unwrap_or(0)
    }

    pub fn subkeys(&self) -> Vec<Key<'a>> {
        let mut out = Vec::new();
        let mut todo: Vec<u32> = u32_at(self.cell, 28).into_iter().collect();
        let mut seen = HashSet::new();
        while let Some(o) = todo.pop() {
            if o == u32::MAX || !seen.insert(o) || out.len() > 200_000 {
                continue;
            }
            let Some(l) = self.hive.cell(o) else { continue };
            let n = u16_at(l, 2).unwrap_or(0) as usize;
            let step = match l.get(..2) {
                Some(b"lf" | b"lh") => 8,
                Some(b"li" | b"ri") => 4,
                _ => continue,
            };
            let items = (0..n).filter_map(|i| u32_at(l, 4 + i * step));
            if l.starts_with(b"ri") {
                todo.extend(items);
            } else {
                out.extend(items.filter_map(|o| self.hive.at(o)));
            }
        }
        out
    }

    pub fn key(&self, path: &str) -> Option<Key<'a>> {
        path.split('\\').try_fold(*self, |k, part| {
            k.subkeys()
                .into_iter()
                .find(|s| s.name().eq_ignore_ascii_case(part))
        })
    }

    pub fn values(&self) -> Vec<RegValue> {
        let n = u32_at(self.cell, 36).unwrap_or(0).min(100_000) as usize;
        let list = u32_at(self.cell, 40).and_then(|o| self.hive.cell(o));
        let Some(list) = list.filter(|_| n > 0) else {
            return vec![];
        };
        (0..n)
            .filter_map(|i| self.value(u32_at(list, i * 4)?))
            .collect()
    }

    fn value(&self, offset: u32) -> Option<RegValue> {
        let v = self.hive.cell(offset)?;
        if !v.starts_with(b"vk") {
            return None;
        }
        let n = u16_at(v, 2)? as usize;
        let len = u32_at(v, 4)?;
        let data = if len >> 31 != 0 {
            v.get(8..8 + (len & 7).min(4) as usize)?.to_vec()
        } else {
            let len = len as usize;
            let c = self.hive.cell(u32_at(v, 8)?)?;
            if len > 16344 && c.starts_with(b"db") {
                // Big values are cut into 16,344-byte pieces.
                let list = self.hive.cell(u32_at(c, 4)?)?;
                let mut d = Vec::new();
                for i in 0..u16_at(c, 2)? as usize {
                    let s = self.hive.cell(u32_at(list, i * 4)?)?;
                    d.extend_from_slice(&s[..s.len().min(16344)]);
                }
                d.truncate(len);
                d
            } else {
                c[..len.min(c.len())].to_vec()
            }
        };
        Some(RegValue {
            name: name(v.get(20..20 + n)?, u16_at(v, 16)? & 1 != 0),
            data,
        })
    }

    pub fn value_named(&self, want: &str) -> Option<RegValue> {
        self.values()
            .into_iter()
            .find(|v| v.name.eq_ignore_ascii_case(want))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garbage_does_not_panic() {
        assert!(Hive::open(vec![0; 10_000]).is_none());
        let mut b = b"regf".to_vec();
        b.resize(12_000, 0xFF);
        b[36..40].copy_from_slice(&0u32.to_le_bytes());
        assert!(Hive::open(b.clone()).unwrap().root().is_none());
        // A root key whose lists point nowhere.
        b[4096..4100].copy_from_slice(&(-200i32).to_le_bytes());
        b[4100..4102].copy_from_slice(b"nk");
        let h = Hive::open(b).unwrap();
        let r = h.root().unwrap();
        assert!(r.subkeys().is_empty() && r.values().is_empty());
        assert!(h.key("Software\\X").is_none());
    }
}
