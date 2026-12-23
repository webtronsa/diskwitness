//! Linux LVM: the logical volumes inside a physical volume, for volumes that
//! lie in one piece on this disk, as nearly all do on a computer with one disk.

use crate::{le32, le64, Partition, Scheme, Table};
use rx_media::{BlockSource, SECTOR};
use std::collections::HashMap;

/// LVM keeps its settings as text: names with braces, lists and values.
enum Node {
    Text(String),
    List(Vec<String>),
    Group(HashMap<String, Node>),
}

impl Node {
    fn get(&self, k: &str) -> Option<&Node> {
        match self {
            Node::Group(g) => g.get(k),
            _ => None,
        }
    }
    fn text(&self, k: &str) -> Option<&str> {
        match self.get(k)? {
            Node::Text(t) => Some(t),
            _ => None,
        }
    }
    fn number(&self, k: &str) -> Option<u64> {
        self.text(k)?.parse().ok()
    }
    fn groups(&self) -> impl Iterator<Item = (&String, &Node)> {
        let all = match self {
            Node::Group(g) => Some(g),
            _ => None,
        };
        all.into_iter()
            .flatten()
            .filter(|(_, n)| matches!(n, Node::Group(_)))
    }
}

fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut c = s.chars().peekable();
    while let Some(x) = c.next() {
        match x {
            '#' => while c.next_if(|&x| x != '\n').is_some() {},
            '"' => {
                let mut t = String::from("\"");
                while let Some(x) = c.next() {
                    match x {
                        '"' => break,
                        '\\' => t.extend(c.next()),
                        x => t.push(x),
                    }
                }
                out.push(t);
            }
            '{' | '}' | '=' | '[' | ']' => out.push(x.into()),
            x if x.is_whitespace() || x == ',' || x == '\0' => {}
            x => {
                let mut t = String::from(x);
                while let Some(x) = c.next_if(|x| !x.is_whitespace() && !"{}=[],\"\0".contains(*x))
                {
                    t.push(x);
                }
                out.push(t);
            }
        }
    }
    out
}

fn group(w: &mut std::vec::IntoIter<String>, depth: u32) -> Option<Node> {
    let mut g = HashMap::new();
    let plain = |s: String| s.strip_prefix('"').map(str::to_string).unwrap_or(s);
    while let Some(name) = w.next() {
        if name == "}" {
            break;
        }
        let v = match w.next()?.as_str() {
            "{" if depth < 16 => group(w, depth + 1)?,
            "=" => match w.next()? {
                open if open == "[" => {
                    Node::List(w.by_ref().take_while(|x| x != "]").map(plain).collect())
                }
                v => Node::Text(plain(v)),
            },
            _ => return None,
        };
        g.insert(name, v);
    }
    Some(Node::Group(g))
}

/// The settings text and the ID of the physical volume at `at`.
fn settings(src: &dyn BlockSource, at: u64) -> Option<(String, String)> {
    let b = src.read_vec(at, 2048).ok()?;
    let label = b
        .as_chunks::<512>()
        .0
        .iter()
        .position(|s| s.starts_with(b"LABELONE") && &s[24..32] == b"LVM2 001")?
        * 512;
    let head = b.get(label + le32(&b, label + 20) as usize..)?;
    let id = String::from_utf8_lossy(head.get(..32)?).into_owned();
    // Two lists of places, each ended by an empty one: data, then settings.
    let mut places = head.get(40..)?.as_chunks::<16>().0.iter();
    places.find(|p| le64(&p[..], 0) == 0)?;
    let area = places.next().map(|p| le64(p, 0)).filter(|&o| o > 0)?;
    let h = src.read_vec(at.saturating_add(area), 512).ok()?;
    if h.get(4..20)? != b" LVM2 x[5A%r0N*>" {
        return None;
    }
    let (size, from, len) = (le64(&h, 32), le64(&h, 40), le64(&h, 48));
    if len == 0 || len > 16 << 20 || from >= size {
        return None;
    }
    // The space is used in turn, so the text may go on at its start.
    let first = len.min(size - from);
    let start = at.checked_add(area)?;
    let mut t = src
        .read_full(start.checked_add(from)?, first as usize)
        .ok()?;
    if first < len {
        t.extend(
            src.read_full(start.checked_add(512)?, (len - first) as usize)
                .ok()?,
        );
    }
    Some((String::from_utf8_lossy(&t).into_owned(), id))
}

/// Add the logical volumes of the physical volume at byte `at`.
pub(crate) fn add(src: &dyn BlockSource, at: u64, t: &mut Table) {
    let Some((text, id)) = settings(src, at) else {
        return;
    };
    let Some(root) = group(&mut words(&text).into_iter(), 0) else {
        t.warnings.push("the LVM settings are damaged".into());
        return;
    };
    let Some((vg, v)) = root.groups().next() else {
        return;
    };
    let extent = v.number("extent_size").unwrap_or(0);
    let here = v.get("physical_volumes").and_then(|p| {
        p.groups()
            .find(|(_, n)| n.text("id").is_some_and(|i| i.replace('-', "") == id))
    });
    let (Some((pv, p)), Some(lvs)) = (here, v.get("logical_volumes")) else {
        return;
    };
    let start = p.number("pe_start").unwrap_or(0);
    let mut lvs: Vec<_> = lvs.groups().collect();
    lvs.sort_by_key(|l| l.0);
    for (name, lv) in lvs {
        // Every segment must follow the one before it, on this disk.
        let place = || -> Option<(u64, u64)> {
            let (mut first, mut done) = (None, 0);
            for i in 1..=lv.number("segment_count")? {
                let s = lv.get(&format!("segment{i}"))?;
                let Some(Node::List(l)) = s.get("stripes") else {
                    return None;
                };
                if s.text("type") != Some("striped") || l.len() != 2 || l[0] != *pv {
                    return None;
                }
                let at: u64 = l[1].parse().ok()?;
                if Some(at) != first.get_or_insert(at).checked_add(done) {
                    return None;
                }
                done = s.number("extent_count")?.checked_add(done)?;
            }
            Some((
                (at / SECTOR).checked_add(start.checked_add(first?.checked_mul(extent)?)?)?,
                done.checked_mul(extent)?,
            ))
        };
        match place() {
            Some((start_lba, sectors)) if sectors > 0 => t.partitions.push(Partition {
                index: t.partitions.len() + 1,
                scheme: Scheme::Lvm,
                start_lba,
                sectors,
                type_id: "LVM".into(),
                type_name: "Linux LVM volume",
                name: format!("{vg}/{name}"),
                bootable: false,
            }),
            _ => t.warnings.push(format!(
                "LVM volume {vg}/{name} is spread over several places or disks, which is not supported yet"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_settings_text() {
        let t = "vg0 {\nid = \"a-b\" # note { }\nextent_size = 8192\nlogical_volumes {\nroot {\nsegment1 {\nstripes = [\n\"pv0\", 5\n]\n}\n}\n}\n}\n";
        let g = group(&mut words(t).into_iter(), 0).unwrap();
        let v = g.get("vg0").unwrap();
        assert_eq!(
            (v.text("id"), v.number("extent_size")),
            (Some("a-b"), Some(8192))
        );
        let s = v.get("logical_volumes").unwrap().get("root").unwrap();
        let Some(Node::List(l)) = s.get("segment1").unwrap().get("stripes") else {
            panic!()
        };
        assert_eq!(*l, ["pv0", "5"]);
        // Cut short or nonsense: no panic.
        for n in 0..t.len() {
            let _ = group(&mut words(&t[..n]).into_iter(), 0);
        }
        let _ = group(&mut words(&"a{".repeat(500)).into_iter(), 0);
    }
}
