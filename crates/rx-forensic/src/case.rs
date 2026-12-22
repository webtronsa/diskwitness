//! A case folder: who is examining what, and a log of everything done.
//!
//! Each log line holds the hash of the line before it, so editing, removing
//! or reordering lines is detected. Someone able to rewrite the whole file
//! could rebuild the chain, so the last hash (the "seal") should also be
//! written down somewhere else, such as a signed exhibit form.

use crate::{now, utc};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Details {
    pub number: String,
    pub examiner: String,
    pub agency: String,
    pub description: String,
    pub created: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub time: String,
    pub action: String,
    pub detail: String,
    pub tool: String,
    pub prev: String,
    pub hash: String,
}

impl Event {
    fn compute(&self) -> String {
        // JSON keeps field boundaries unambiguous.
        let v = serde_json::json!([
            self.seq,
            self.time,
            self.action,
            self.detail,
            self.tool,
            self.prev
        ]);
        hex::encode(Sha256::digest(v.to_string()))
    }
}

pub struct Case {
    dir: PathBuf,
    pub details: Details,
}

/// What [`Case::check`] found.
#[derive(Debug, Serialize)]
pub struct Check {
    pub events: usize,
    pub seal: String,
    /// First problem in the log, if any.
    pub problem: Option<String>,
}

impl Case {
    pub fn create(dir: &Path, mut details: Details) -> Result<Case> {
        if dir.join("case.json").exists() {
            bail!("{} already holds a case", dir.display());
        }
        if details.number.trim().is_empty() || details.examiner.trim().is_empty() {
            bail!("a case needs a case number and an examiner");
        }
        details.created = utc(now());
        std::fs::create_dir_all(dir)?;
        let text = serde_json::to_vec_pretty(&details)?;
        std::fs::write(dir.join("case.json"), &text)?;
        let c = Case {
            dir: dir.to_path_buf(),
            details,
        };
        // Ties case.json to the log.
        c.log(
            "case opened",
            &format!("case.json SHA-256 {}", hex::encode(Sha256::digest(&text))),
        )?;
        Ok(c)
    }

    pub fn open(dir: &Path) -> Result<Case> {
        let p = dir.join("case.json");
        let text = std::fs::read(&p).with_context(|| format!("no case at {}", dir.display()))?;
        Ok(Case {
            dir: dir.to_path_buf(),
            details: serde_json::from_slice(&text).context("case.json is damaged")?,
        })
    }

    fn log_path(&self) -> PathBuf {
        self.dir.join("custody-log.jsonl")
    }

    pub fn events(&self) -> Result<Vec<Event>> {
        let text = std::fs::read_to_string(self.log_path()).context("the case log is missing")?;
        text.lines()
            .enumerate()
            .map(|(i, l)| {
                serde_json::from_str(l).with_context(|| format!("log line {} is damaged", i + 1))
            })
            .collect()
    }

    /// Add a line to the log. Refuses when the log has been altered.
    pub fn log(&self, action: &str, detail: &str) -> Result<Event> {
        let (seq, prev) = if self.log_path().exists() {
            let events = self.events()?;
            if let Some(p) = chain_problem(&events) {
                bail!("the case log has been altered ({p}); nothing was added");
            }
            events
                .last()
                .map_or((1, String::new()), |e| (e.seq + 1, e.hash.clone()))
        } else if action == "case opened" {
            (1, String::new())
        } else {
            bail!("the case log is missing");
        };
        let mut e = Event {
            seq,
            time: utc(now()),
            action: action.into(),
            detail: detail.into(),
            tool: format!("DiskWitness {}", env!("CARGO_PKG_VERSION")),
            prev,
            hash: String::new(),
        };
        e.hash = e.compute();
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())?;
        writeln!(f, "{}", serde_json::to_string(&e)?)?;
        f.sync_all()?;
        Ok(e)
    }

    pub fn check(&self) -> Check {
        let events = match self.events() {
            Ok(e) => e,
            Err(e) => {
                return Check {
                    events: 0,
                    seal: String::new(),
                    problem: Some(format!("{e:#}")),
                }
            }
        };
        let problem = chain_problem(&events).or_else(|| {
            let sum = std::fs::read(self.dir.join("case.json"))
                .map(|t| hex::encode(Sha256::digest(t)))
                .unwrap_or_default();
            (!events[0].detail.ends_with(&sum) || sum.is_empty())
                .then(|| "case.json changed after the case was opened".to_string())
        });
        Check {
            events: events.len(),
            seal: events.last().map(|e| e.hash.clone()).unwrap_or_default(),
            problem,
        }
    }

    /// A printable report of the case and its log.
    pub fn report_html(&self) -> Result<String> {
        let c = self.check();
        let d = &self.details;
        let mut rows = String::new();
        for e in self.events().unwrap_or_default() {
            rows += &format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td class=h>{}</td></tr>\n",
                e.seq,
                esc(&e.time),
                esc(&e.action),
                esc(&e.detail).replace('\n', "<br>"),
                esc(&e.hash)
            );
        }
        let state = match &c.problem {
            None => {
                "<p class=ok>The log is intact: every entry matches the one before it.</p>".into()
            }
            Some(p) => format!("<p class=bad>THE LOG HAS BEEN ALTERED: {}</p>", esc(p)),
        };
        Ok(format!(
            "<!doctype html><html lang=en><meta charset=utf-8><title>Case {n}</title><style>\
body{{font:14px/1.5 system-ui,sans-serif;max-width:1000px;margin:32px auto;padding:0 16px;color:#111}}\
table{{border-collapse:collapse;width:100%}}td,th{{border:1px solid #bbb;padding:6px;text-align:left;vertical-align:top;overflow-wrap:anywhere}}\
.h{{font:11px monospace;width:22%}}.ok{{color:#0a6b35}}.bad{{color:#b00020;font-weight:700}}</style>\
<h1>Case {n}</h1><table><tr><th>Examiner<td>{x}<tr><th>Organisation<td>{a}<tr><th>Description<td>{s}<tr><th>Opened<td>{o}\
<tr><th>Seal (last log hash)<td class=h>{seal}</table>{state}\
<p>All times are UTC, taken from the clock of the computer used. Keep a copy of the seal outside this folder: it shows that the log was not rewritten.</p>\
<h2>Log</h2><table><tr><th>#<th>Time<th>Action<th>Detail<th>SHA-256</tr>\n{rows}</table></html>\n",
            n = esc(&d.number),
            x = esc(&d.examiner),
            a = esc(&d.agency),
            s = esc(&d.description),
            o = esc(&d.created),
            seal = esc(&c.seal),
        ))
    }
}

fn chain_problem(events: &[Event]) -> Option<String> {
    if events.is_empty() {
        return Some("the log is empty".into());
    }
    let mut prev = String::new();
    for (i, e) in events.iter().enumerate() {
        if e.seq != i as u64 + 1 || e.prev != prev || e.compute() != e.hash {
            return Some(format!("entry {} does not match", i + 1));
        }
        prev = e.hash.clone();
    }
    None
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(dir: &Path) -> Case {
        let d = Details {
            number: "42/2026".into(),
            examiner: "A <b>".into(),
            ..Default::default()
        };
        Case::create(dir, d).unwrap()
    }

    #[test]
    fn altered_log_is_detected() {
        let t = tempfile::tempdir().unwrap();
        let c = new(t.path());
        c.log("scan", "disk 1").unwrap();
        c.log("scan", "disk 2").unwrap();
        assert!(c.check().problem.is_none());
        assert!(c.report_html().unwrap().contains("A &lt;b&gt;"));
        let p = c.log_path();
        let good = std::fs::read_to_string(&p).unwrap();
        // Edited text.
        std::fs::write(&p, good.replace("disk 1", "disk 9")).unwrap();
        assert!(c.check().problem.is_some());
        assert!(c.log("more", "").is_err());
        // Removed line.
        let mut l: Vec<&str> = good.lines().collect();
        l.remove(1);
        std::fs::write(&p, l.join("\n") + "\n").unwrap();
        assert!(c.check().problem.is_some());
    }

    #[test]
    fn altered_details_are_detected() {
        let t = tempfile::tempdir().unwrap();
        let c = new(t.path());
        let p = t.path().join("case.json");
        let s = std::fs::read_to_string(&p).unwrap();
        std::fs::write(&p, s.replace("42/2026", "43/2026")).unwrap();
        assert!(c.check().problem.is_some());
    }
}
