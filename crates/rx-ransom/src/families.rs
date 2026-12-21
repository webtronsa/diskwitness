//! Family identification from appended extensions and ransom-note names.
//! The database is `signatures/ransomware.json`, compiled in and
//! overridable at runtime with `--signatures <file>`.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const BUILTIN: &str = include_str!("../../../signatures/ransomware.json");

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Family {
    pub name: String,
    pub extensions: Vec<String>,
    pub notes: Vec<String>,
    pub decryptor: String,
    #[serde(default)]
    pub refs: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct Db {
    pub families: Vec<Family>,
}

impl Db {
    pub fn builtin() -> Self {
        serde_json::from_str(BUILTIN).expect("built-in ransomware.json is valid")
    }
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub family: Family,
    pub score: u32,
    pub evidence: Vec<String>,
}

/// Rank families from what the scan saw. `ext_counts` holds appended
/// (unknown) extensions with how many files carry them; `notes` holds the
/// file names of suspected ransom notes.
pub fn identify(db: &Db, ext_counts: &HashMap<String, usize>, notes: &[String]) -> Vec<Candidate> {
    let mut out = Vec::new();
    for f in &db.families {
        let mut score = 0;
        let mut ev = Vec::new();
        for e in &f.extensions {
            if let Some(&n) = ext_counts.get(&e.to_ascii_lowercase()) {
                score += 10 + (n.min(1000) as u32 / 10);
                ev.push(format!("{n} file(s) with extension .{e}"));
            }
        }
        for pat in &f.notes {
            let p = pat.to_ascii_lowercase();
            for n in notes {
                let nl = n.to_ascii_lowercase();
                // Generic names like readme.txt score low; specific ones high.
                let specific = p.len() > 12 || p.contains('@') || p.contains('!');
                if nl == p {
                    score += if specific { 20 } else { 2 };
                    ev.push(format!("ransom note '{n}'"));
                } else if (p.ends_with('-') && nl.starts_with(&p))
                    || (p.starts_with('-') && nl.ends_with(&p))
                {
                    score += 5;
                    ev.push(format!("ransom note pattern '{pat}' matched '{n}'"));
                }
            }
        }
        if score > 0 {
            ev.dedup();
            out.push(Candidate {
                family: f.clone(),
                score,
                evidence: ev,
            });
        }
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.score));
    out
}

/// File names that look like ransom notes, independent of family.
pub fn looks_like_note(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let ext_ok =
        n.ends_with(".txt") || n.ends_with(".html") || n.ends_with(".hta") || n.ends_with(".htm");
    let words = [
        "readme",
        "read_me",
        "read-me",
        "decrypt",
        "recover",
        "restore",
        "how_to",
        "how to",
        "instructions",
        "help_",
    ];
    ext_ok && words.iter().any(|w| n.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn builtin_parses_and_identifies() {
        let db = Db::builtin();
        assert!(db.families.len() > 10);
        let mut ex = HashMap::new();
        ex.insert("akira".to_string(), 500);
        let c = identify(&db, &ex, &["akira_readme.txt".into()]);
        assert_eq!(c[0].family.name, "Akira");
        assert!(looks_like_note("HOW_TO_DECRYPT.txt"));
        assert!(!looks_like_note("budget.xlsx"));
    }
}
