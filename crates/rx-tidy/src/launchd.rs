//! Reads what macOS's launchd is told to start: the property lists of its
//! agents and daemons, and its own list of the ones switched off.

use std::collections::HashMap;
use std::io::Cursor;

#[derive(Debug, PartialEq)]
pub struct Job {
    pub label: String,
    /// The program and its arguments
    pub command: Vec<String>,
    /// Off unless launchd was told otherwise
    pub disabled: bool,
    /// When it runs, in plain words
    pub when: String,
}

pub fn parse(bytes: &[u8]) -> Option<Job> {
    let v = plist::Value::from_reader(Cursor::new(bytes)).ok()?;
    let d = v.as_dictionary()?;
    let text = |k: &str| d.get(k).and_then(|v| v.as_string()).map(str::to_string);
    let on = |k: &str| d.get(k).and_then(|v| v.as_boolean()) == Some(true);
    let mut command: Vec<String> = d
        .get("ProgramArguments")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_string().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if let Some(p) = text("Program") {
        if command.is_empty() {
            command.push(p);
        } else {
            // `Program` is what runs; the first argument is then only a name.
            command[0] = p;
        }
    }
    // `KeepAlive` can also be a list of conditions.
    let kept = on("KeepAlive")
        || d.get("KeepAlive")
            .is_some_and(|v| v.as_dictionary().is_some());
    let timed = d.contains_key("StartInterval") || d.contains_key("StartCalendarInterval");
    let when = match (on("RunAtLoad"), kept, timed) {
        (_, true, _) => "Kept running",
        (true, _, true) => "At start, then on a schedule",
        (true, _, false) => "At start",
        (false, _, true) => "On a schedule",
        _ => "When something needs it",
    };
    Some(Job {
        label: text("Label")?,
        command,
        disabled: on("Disabled"),
        when: when.into(),
    })
}

/// The choices in `launchctl print-disabled`: label, and whether it is off.
pub fn parse_disabled(text: &str) -> HashMap<String, bool> {
    text.lines()
        .filter_map(|l| {
            let (label, state) = l.trim().split_once(" => ")?;
            let label = label.strip_prefix('"')?.strip_suffix('"')?;
            // Older versions write true and false.
            Some((label.into(), matches!(state.trim(), "disabled" | "true")))
        })
        .collect()
}

/// Labels go into a command, so only plain ones are accepted.
pub fn is_plain(label: &str) -> bool {
    !label.is_empty()
        && !label.starts_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(body: &str) -> Option<Job> {
        parse(format!(r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>{body}</dict></plist>"#).as_bytes())
    }

    #[test]
    fn reads_jobs() {
        let j = job("<key>Label</key><string>com.example.sync</string><key>Program</key><string>/opt/real</string><key>ProgramArguments</key><array><string>sync</string><string>--quiet</string></array><key>RunAtLoad</key><true/>").unwrap();
        assert_eq!(j.command, ["/opt/real", "--quiet"]);
        assert_eq!((j.when.as_str(), j.disabled), ("At start", false));
        let j = job("<key>Label</key><string>x</string><key>Disabled</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>").unwrap();
        assert_eq!((j.when.as_str(), j.disabled), ("Kept running", true));
        assert_eq!(job("<key>Program</key><string>/x</string>"), None);
        assert_eq!(parse(b"not a list"), None);
    }

    #[test]
    fn reads_the_list_of_switched_off_items() {
        let m = parse_disabled("disabled services = {\n\t\t\"com.a\" => disabled\n\t\t\"com.b\" => enabled\n\t\t\"com.c\" => true\n\t}\n");
        assert_eq!((m["com.a"], m["com.b"], m["com.c"]), (true, false, true));
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn only_plain_labels_reach_a_command() {
        assert!(is_plain("com.example.My-App_2"));
        for bad in ["", "-x", "a b", "a\"; rm -rf ~", "a/b", "a$(b)"] {
            assert!(!is_plain(bad), "{bad}");
        }
    }
}
