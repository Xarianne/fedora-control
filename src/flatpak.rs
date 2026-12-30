//! Previewing Flatpak changes by keeping one Flatpak process waiting.
//!
//! Flatpak lists its complete plan and then asks "Proceed?". We read that list,
//! show it, and only then answer. The process that made the plan is the one
//! that carries it out. Flatpak only asks when it is talking to a terminal, so
//! it runs in a pseudo-terminal.

use crate::config::Scope;
use crate::runner::{scope_flag, CommandResult};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// How long Flatpak may stay silent while working out its plan.
const PLAN_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Install,
    Update,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ref {
    pub op: Op,
    pub id: String,
    pub branch: String,
    /// Upper limit such as "< 150.5 MB"; empty when removing.
    pub download: String,
}

/// A Flatpak process waiting for our answer. Dropping it answers "no".
#[derive(Debug)]
pub struct Session {
    pub refs: Vec<Ref>,
    child: Child,
    pty: File,
    finished: bool,
}

pub fn install(scope: Scope, remote: &str, apps: &[String]) -> Result<Option<Session>, String> {
    let mut args = vec!["install", scope_flag(scope), remote];
    args.extend(apps.iter().map(String::as_str));
    start(&args)
}

pub fn uninstall(scope: Scope, app: &str) -> Result<Option<Session>, String> {
    start(&["uninstall", scope_flag(scope), app])
}

fn open_pty() -> io::Result<(File, OwnedFd)> {
    let mut master = -1;
    let mut slave = -1;
    // Wide enough that Flatpak never shortens names in its table.
    let size = libc::winsize {
        ws_row: 200,
        ws_col: 500,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: both out-pointers are valid, and the unused arguments may be null.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &size as *const _ as *mut _,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openpty succeeded, so we exclusively own both descriptors.
    let (master, slave) = unsafe { (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
        // Otherwise an unrelated child could hold the terminal open.
        // SAFETY: fd is a valid descriptor we own.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((master, slave))
}

fn start(args: &[&str]) -> Result<Option<Session>, String> {
    let launch = || -> io::Result<(Child, File)> {
        let (pty, slave) = open_pty()?;
        let child = Command::new("flatpak")
            .args(args)
            // The output is parsed, so it must not be translated.
            .env("LC_ALL", "C.UTF-8")
            .env_remove("LANGUAGE")
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave))
            .spawn()?;
        Ok((child, pty))
    };
    let (child, pty) = launch().map_err(|e| format!("Failed to launch flatpak: {e}"))?;
    let mut session = Session {
        refs: Vec::new(),
        child,
        pty,
        finished: false,
    };

    let mut log = String::new();
    loop {
        let text = clean(&session.read_until_prompt(Some(PLAN_TIMEOUT))?);
        log.push_str(&text);
        match question(&text) {
            None => {
                let ok = session.wait()?;
                return if ok { Ok(None) } else { Err(tidy(&log)) };
            }
            Some(q) if q.starts_with("Proceed with these changes") => {
                session.refs = parse_table(&text)?;
                return Ok(Some(session));
            }
            // Only picks the runtime; it is then part of the list to confirm.
            Some(q) if q.starts_with("Do you want to install it?") => session
                .pty
                .write_all(b"y\n")
                .map_err(|e| format!("Lost contact with flatpak: {e}"))?,
            Some(_) => {
                return Err(format!(
                    "Flatpak asked a question this app can't answer for you:\n\n{}",
                    tidy(&log)
                ))
            }
        }
    }
}

impl Session {
    /// Reads until Flatpak asks something or exits.
    fn read_until_prompt(&mut self, timeout: Option<Duration>) -> Result<String, String> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let mut poll = libc::pollfd {
                fd: self.pty.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = timeout.map_or(-1, |t| t.as_millis() as libc::c_int);
            // SAFETY: `poll` is one valid pollfd for the duration of the call.
            match unsafe { libc::poll(&mut poll, 1, ms) } {
                0 => return Err("Flatpak took too long to answer.".to_string()),
                n if n < 0 => {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(format!("Lost contact with flatpak: {err}"));
                }
                _ => {}
            }
            match self.pty.read(&mut chunk) {
                // A terminal reports an error, not end-of-file, once the program exits.
                Ok(0) | Err(_) => return Ok(String::from_utf8_lossy(&buf).into_owned()),
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
            let text = String::from_utf8_lossy(&buf);
            if question(&clean(&text)).is_some() {
                return Ok(text.into_owned());
            }
        }
    }

    fn wait(&mut self) -> Result<bool, String> {
        let status = self
            .child
            .wait()
            .map_err(|e| format!("Lost contact with flatpak: {e}"))?;
        self.finished = true;
        Ok(status.success())
    }

    /// Answers "yes" to the plan that was shown.
    pub fn confirm(mut self) -> CommandResult {
        let run = |s: &mut Self| -> Result<(bool, String), String> {
            s.pty
                .write_all(b"y\n")
                .map_err(|e| format!("Lost contact with flatpak: {e}"))?;
            let text = clean(&s.read_until_prompt(None)?);
            if question(&text).is_some() {
                // Not part of what was approved; dropping the session says no.
                return Err(format!(
                    "Flatpak asked an unexpected question, so it was stopped:\n\n{}",
                    tidy(&text)
                ));
            }
            Ok((s.wait()?, tidy(&text)))
        };
        match run(&mut self) {
            Ok((success, output)) => CommandResult {
                success,
                output,
                ..Default::default()
            },
            Err(e) => CommandResult::err(e),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// The question on the last line, if Flatpak is waiting for an answer.
fn question(text: &str) -> Option<&str> {
    let last = text.lines().last()?.trim();
    let asks = last.ends_with("[Y/n]:")
        || last.ends_with("[y/n]:")
        || last.ends_with("[y/N]:")
        || last.ends_with("to abort):")
        || last.ends_with("to abort) [0]:")
        || last.ends_with("Password:")
        || last.ends_with("Username:");
    asks.then_some(last)
}

/// Removes colour codes, progress markers and other terminal control sequences.
fn clean(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            // A redrawn progress line
            '\r' => out.push('\n'),
            '\u{a0}' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Drops blank and progress lines so the log stays readable.
fn tidy(text: &str) -> String {
    text.lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty() && !l.contains('█') && !l.contains("0 bytes/s"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reads Flatpak's numbered list, refusing anything unfamiliar.
fn parse_table(text: &str) -> Result<Vec<Ref>, String> {
    let odd = |line: &str| format!("Could not understand Flatpak's preview at this line:\n{line}");
    let mut refs = Vec::new();
    let mut in_table = false;
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.starts_with(&["ID", "Branch", "Op"]) {
            in_table = true;
            continue;
        }
        if !in_table || fields.is_empty() {
            continue;
        }
        if question(line).is_some() {
            break;
        }
        let number = fields[0].strip_suffix('.').and_then(|n| n.parse().ok());
        if number != Some(refs.len() + 1) || fields.len() < 4 {
            return Err(odd(line));
        }
        let op = match fields[3] {
            "i" => Op::Install,
            "u" => Op::Update,
            "r" => Op::Remove,
            _ => return Err(odd(line)),
        };
        refs.push(Ref {
            op,
            id: fields[1].to_string(),
            branch: fields[2].to_string(),
            download: fields.get(5..).unwrap_or_default().join(" "),
        });
    }
    if refs.is_empty() {
        return Err(format!("Flatpak did not list its changes:\n{}", tidy(text)));
    }
    Ok(refs)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALL: &str = "Looking for matches…\r\n\r\n\x1b[1m        ID        Branch      Op Remote  Download\x1b[22m\r\n 1.     org.example.Platform 51 i  flathub < 435.0\u{a0}MB\r\n 2.     org.example.App stable u  flathub < 2.0\u{a0}MB (partial)\r\n\r\nProceed with these changes to the system installation? [Y/n]: ";

    #[test]
    fn reads_the_waiting_plan() {
        let text = clean(INSTALL);
        assert!(question(&text).unwrap().starts_with("Proceed with"));
        let refs = parse_table(&text).unwrap();
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].download, "< 435.0 MB");
        assert_eq!(refs[1].op, Op::Update);
    }

    #[test]
    fn unfamiliar_output_is_refused() {
        assert!(parse_table(&clean(INSTALL).replace(" i ", " x ")).is_err());
        assert!(parse_table(&clean(INSTALL).replace(" 2. ", " 3. ")).is_err());
        assert!(parse_table("something else\n").is_err());
    }
}
