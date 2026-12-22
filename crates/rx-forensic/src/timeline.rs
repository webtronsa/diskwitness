//! File activity in time order, live and deleted files together.

use crate::{csv, utc};
use rx_fs::undelete::Entry;
use serde::Serialize;
use std::io::{self, Write};

#[derive(Debug, Clone, Serialize)]
pub struct Event<'a> {
    pub time: i64,
    /// "created" or "modified".
    pub what: &'static str,
    pub path: &'a str,
    pub size: u64,
    pub deleted: bool,
    pub fs: &'static str,
    pub volume_offset: u64,
}

pub fn build(entries: &[Entry], from: Option<i64>, to: Option<i64>) -> Vec<Event<'_>> {
    let mut v: Vec<Event> = entries
        .iter()
        .flat_map(|e| {
            [("created", e.created), ("modified", e.modified)]
                .into_iter()
                .filter_map(move |(what, t)| {
                    Some(Event {
                        time: t?,
                        what,
                        path: &e.path,
                        size: e.size,
                        deleted: e.deleted,
                        fs: e.fs,
                        volume_offset: e.volume_offset,
                    })
                })
        })
        .filter(|e| from.is_none_or(|f| e.time >= f) && to.is_none_or(|t| e.time <= t))
        .collect();
    v.sort_by(|a, b| (a.time, a.path, a.what).cmp(&(b.time, b.path, b.what)));
    v
}

pub fn write_csv(events: &[Event], mut w: impl Write) -> io::Result<()> {
    writeln!(w, "time,event,state,size,filesystem,volume_offset,path")?;
    for e in events {
        writeln!(
            w,
            "{},{},{},{},{},{},{}",
            utc(e.time),
            e.what,
            if e.deleted { "deleted" } else { "live" },
            e.size,
            e.fs,
            e.volume_offset,
            csv(e.path)
        )?;
    }
    Ok(())
}

/// `YYYY-MM-DD` to Unix seconds at the start of that day (UTC).
pub fn parse_day(s: &str) -> Option<i64> {
    let mut p = s.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, d) = (p.next()??, p.next()??, p.next()??);
    if p.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let t = (era * 146_097 + doe - 719_468) * 86400;
    // Rejects dates such as 31 February.
    utc(t)
        .starts_with(&format!("{y:04}-{m:02}-{d:02}"))
        .then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn days() {
        assert_eq!(parse_day("1970-01-02"), Some(86400));
        assert_eq!(
            parse_day("2024-02-29").map(utc).unwrap(),
            "2024-02-29T00:00:00Z"
        );
        assert_eq!(parse_day("2023-02-29"), None);
        assert_eq!(parse_day("yesterday"), None);
    }
}
