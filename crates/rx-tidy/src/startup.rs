//! What starts by itself: programs, scheduled tasks and services on Windows;
//! login items, agents and daemons on a Mac. Items are switched off the way
//! Task Manager and launchd do it, so they can always be switched on again.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    /// Names the item in `set`
    pub id: String,
    /// `run`, `folder`, `app`, `task`, `service`; on a Mac `login`, `agent`, `daemon`
    pub kind: String,
    pub name: String,
    pub command: String,
    /// The program it starts, if known
    pub path: String,
    pub company: String,
    pub about: String,
    pub enabled: bool,
    /// Services on Windows: `automatic`, `delayed`, `manual` or `disabled`
    pub mode: Option<String>,
    pub running: Option<bool>,
    /// For every user of this computer; changing it needs administrator rights
    pub machine: bool,
    /// Belongs to the system, so it is shown but not changed
    pub system: bool,
    /// The program is no longer there
    pub missing: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Listing {
    pub items: Vec<Item>,
    /// What could not be read
    pub problems: Vec<String>,
}

fn sorted(mut l: Listing) -> Listing {
    l.items
        .sort_by_cached_key(|i| (i.system, i.name.to_lowercase(), i.id.clone()));
    l
}

/// Everything that starts by itself on this computer.
pub fn list() -> Result<Listing> {
    imp::list().map(sorted)
}

/// Switches one item: `enabled` or `disabled`; for Windows services
/// `automatic`, `delayed`, `manual` or `disabled`. Returns it as it is now.
/// This decides what starts next time; it does not stop a running program.
pub fn set(id: &str, mode: &str) -> Result<Item> {
    let modes: &[&str] = if id.starts_with("service:") {
        &["automatic", "delayed", "manual", "disabled"]
    } else {
        &["enabled", "disabled"]
    };
    if !modes.contains(&mode) {
        bail!("choose one of: {}", modes.join(", "));
    }
    imp::set(id, mode)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use anyhow::Context;
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    #[derive(Deserialize)]
    struct Answer {
        error: Option<String>,
        #[serde(default)]
        items: Vec<Item>,
        #[serde(default)]
        problems: Vec<String>,
    }

    fn run(action: &str, id: &str, mode: &str) -> Result<Listing> {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let out = std::process::Command::new(format!(
            r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"
        ))
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(include_str!("startup.ps1"))
        .env("DW_ACTION", action)
        .env("DW_ID", id)
        .env("DW_MODE", mode)
        // Started from PowerShell 7, its own module folders come first and break 5.1.
        .env_remove("PSModulePath")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("PowerShell could not be started")?;
        let a: Answer = serde_json::from_slice(&out.stdout).with_context(|| {
            let e = String::from_utf8_lossy(&out.stderr);
            format!("Windows gave no usable answer. {}", e.trim())
        })?;
        match a.error {
            Some(e) => bail!(e),
            None => Ok(Listing {
                items: a.items,
                problems: a.problems,
            }),
        }
    }

    pub fn list() -> Result<Listing> {
        run("list", "", "")
    }

    pub fn set(id: &str, mode: &str) -> Result<Item> {
        run("set", id, mode)?
            .items
            .pop()
            .context("Windows did not confirm the change")
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use crate::launchd;
    use anyhow::Context;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// Output of a system command, or its error text.
    fn run(cmd: &str, args: &[&str]) -> Result<String> {
        let o = Command::new(cmd).args(args).output()?;
        if !o.status.success() {
            bail!("{}", String::from_utf8_lossy(&o.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    }

    /// Who runs this, and whose agents to look at: under `sudo`, the person behind it.
    fn ids() -> Result<(bool, String)> {
        let me = run("/usr/bin/id", &["-u"])?.trim().to_string();
        let root = me == "0";
        let user = std::env::var("SUDO_UID")
            .ok()
            .filter(|u| root && !u.is_empty() && u.bytes().all(|b| b.is_ascii_digit()));
        Ok((root, user.unwrap_or(me)))
    }

    /// Kind, folder, launchd domain, and whether it is for every user.
    fn places(uid: &str) -> Vec<(&'static str, PathBuf, String, bool)> {
        let gui = format!("gui/{uid}");
        let mut v = vec![
            ("agent", "/Library/LaunchAgents".into(), gui.clone(), true),
            (
                "daemon",
                "/Library/LaunchDaemons".into(),
                "system".into(),
                true,
            ),
        ];
        if let Some(h) = std::env::var_os("HOME") {
            v.push((
                "agent",
                Path::new(&h).join("Library/LaunchAgents"),
                gui,
                false,
            ));
        }
        v
    }

    fn jobs(only: Option<&str>) -> Result<Listing> {
        let (_, uid) = ids()?;
        let mut out = Listing::default();
        for (kind, dir, domain, machine) in places(&uid) {
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            let off = match run("/bin/launchctl", &["print-disabled", &domain]) {
                Ok(t) => launchd::parse_disabled(&t),
                Err(e) => {
                    out.problems
                        .push(format!("Could not ask launchd what is off: {e}"));
                    Default::default()
                }
            };
            for f in files.flatten() {
                let p = f.path();
                if p.extension().is_none_or(|e| e != "plist") {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&p) else {
                    out.problems.push(format!("Could not read {}", p.display()));
                    continue;
                };
                let Some(j) = launchd::parse(&bytes) else {
                    out.problems.push(format!("{} is damaged", p.display()));
                    continue;
                };
                let id = format!("{kind}:{}", j.label);
                if only.is_some_and(|o| o != id) {
                    continue;
                }
                let path = j.command.first().cloned().unwrap_or_default();
                let gone = path.starts_with('/')
                    && std::fs::metadata(&path)
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                let running = launchd::is_plain(&j.label).then(|| {
                    run(
                        "/bin/launchctl",
                        &["print", &format!("{domain}/{}", j.label)],
                    )
                    .is_ok_and(|t| t.lines().any(|l| l.trim() == "state = running"))
                });
                out.items.push(Item {
                    enabled: !off.get(&j.label).copied().unwrap_or(j.disabled),
                    system: j.label.starts_with("com.apple."),
                    kind: kind.into(),
                    name: j.label,
                    command: j.command.join(" "),
                    path,
                    company: String::new(),
                    about: j.when,
                    mode: None,
                    running,
                    machine,
                    missing: gone,
                    id,
                });
            }
        }
        Ok(out)
    }

    #[derive(Deserialize)]
    struct Login {
        name: Option<String>,
        path: Option<String>,
    }

    /// macOS asks the user before it lets one program question another, so this can wait.
    fn login_items() -> Result<Vec<Item>> {
        const ASK: &str = "JSON.stringify(Application('System Events').loginItems().map(i => ({ name: i.name(), path: i.path() })))";
        let mut c = Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", ASK])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let from = Instant::now();
        while c.try_wait()?.is_none() {
            if from.elapsed() > Duration::from_secs(30) {
                let _ = c.kill();
                let _ = c.wait();
                bail!("macOS gave no answer");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let o = c.wait_with_output()?;
        if !o.status.success() {
            bail!("{}", String::from_utf8_lossy(&o.stderr).trim());
        }
        let v: Vec<Login> = serde_json::from_slice(&o.stdout)?;
        Ok(v.into_iter()
            .map(|l| {
                let (name, path) = (l.name.unwrap_or_default(), l.path.unwrap_or_default());
                Item {
                    id: format!("login:{name}"),
                    kind: "login".into(),
                    missing: !path.is_empty() && !Path::new(&path).exists(),
                    name,
                    command: path.clone(),
                    path,
                    company: String::new(),
                    about: "Opens when you log in".into(),
                    enabled: true,
                    mode: None,
                    running: None,
                    machine: false,
                    system: false,
                }
            })
            .collect())
    }

    pub fn list() -> Result<Listing> {
        let mut l = jobs(None)?;
        match login_items() {
            Ok(v) => l.items.extend(v),
            Err(e) => l.problems.push(format!(
                "Could not read the login items ({e}). System Settings, General, Login Items shows them."
            )),
        }
        Ok(l)
    }

    fn find(id: &str) -> Result<Item> {
        jobs(Some(id))?
            .items
            .pop()
            .context("This item is no longer there. Refresh the list.")
    }

    pub fn set(id: &str, mode: &str) -> Result<Item> {
        if id.starts_with("login:") {
            bail!("Login items are changed in System Settings, General, Login Items.");
        }
        let item = find(id)?;
        if item.system || !launchd::is_plain(&item.name) {
            bail!("DiskWitness does not change this item.");
        }
        let (root, uid) = ids()?;
        let daemon = item.kind == "daemon";
        let domain = if daemon {
            "system".to_string()
        } else {
            format!("gui/{uid}")
        };
        let verb = if mode == "disabled" {
            "disable"
        } else {
            "enable"
        };
        let target = format!("{domain}/{}", item.name);
        if daemon && !root {
            // macOS shows its own password window; the password never comes here.
            // The label holds only letters, digits, dots, dashes and underscores.
            let s = format!(
                "do shell script \"/bin/launchctl {verb} {target}\" with administrator privileges"
            );
            run("/usr/bin/osascript", &["-e", &s])?;
        } else {
            run("/bin/launchctl", &[verb, &target])?;
        }
        let now = find(id)?;
        if now.enabled != (mode != "disabled") {
            bail!("macOS did not keep the change.");
        }
        Ok(now)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::*;
    pub fn list() -> Result<Listing> {
        bail!("Startup items are shown on Windows and macOS only")
    }
    pub fn set(_: &str, _: &str) -> Result<Item> {
        list().map(|_| unreachable!())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_modes() {
        for (id, mode) in [("run:HKCU:x", "manual"), ("service:x", "enabled")] {
            assert!(set(id, mode).unwrap_err().to_string().contains("choose"));
        }
    }

    /// Reads this computer; changes nothing.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn lists_this_computer() {
        let l = list().unwrap();
        for i in &l.items {
            assert!(!i.id.is_empty() && !i.name.is_empty(), "{i:?}");
        }
        let gone = if cfg!(windows) {
            "service:dw-none"
        } else {
            "agent:dw-none"
        };
        let e = set(gone, "disabled").unwrap_err().to_string();
        assert!(e.contains("no longer there"), "{e}");
    }

    #[cfg(windows)]
    #[test]
    fn leaves_windows_services_alone() {
        let l = list().unwrap();
        assert!(l.problems.is_empty(), "{:?}", l.problems);
        let i = l.items.iter().find(|i| i.id == "service:EventLog").unwrap();
        assert!(i.system && i.running == Some(true));
        let e = set("service:EventLog", "manual").unwrap_err();
        assert!(e.to_string().contains("belongs to Windows"), "{e}");
    }
}
