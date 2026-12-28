//! What the launcher has started and is still running, and what went wrong
//! with what isn't.
//!
//! Hyprland starts most apps, so they're not the shell's children to wait
//! for. Instead each runs under a small sh that sends its output to a log
//! and leaves its exit code in a file, which the shell watches for. That
//! also carries the counts over a restart of the shell.
//!
//! Everything is in ~/.local/state/eclipse-shell/launches/: a .json and a
//! .log per launch, and the exit codes in ended/, apart from the logs so that
//! an app writing to its log doesn't wake the shell. A launch that ends well
//! leaves nothing behind.

use std::cell::{Cell, RefCell};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};
use gtk4 as gtk;
use serde::{Deserialize, Serialize};

use crate::config::{self, state_dir};
use crate::notifications;

/// Failed launches kept per app.
const KEPT_FAILURES: usize = 5;
/// A running app's log is emptied when it passes this many bytes.
const MAX_LOG: u64 = 8 * 1024 * 1024;
const TRIM_EVERY: Duration = Duration::from_secs(60);
/// An app that fails within this many seconds failed to start.
const STARTING: i64 = 15;
/// How long a launch has to show up among the processes, in seconds.
const SETTLING: i64 = 10;

#[derive(Clone, Serialize, Deserialize)]
struct Launch {
    /// The desktop entry's id.
    id: String,
    name: String,
    icon: String,
    /// Unix seconds.
    started: i64,
    /// None while it runs.
    code: Option<i32>,
    /// What its files are called.
    #[serde(skip)]
    stem: String,
}

impl Launch {
    fn log(&self) -> PathBuf {
        dir().join(format!("{}.log", self.stem))
    }

    fn json(&self) -> PathBuf {
        dir().join(format!("{}.json", self.stem))
    }

    fn save(&self) -> std::io::Result<()> {
        std::fs::write(self.json(), serde_json::to_string(self).map_err(std::io::Error::other)?)
    }

    fn delete(&self) {
        let _ = std::fs::remove_file(self.log());
        let _ = std::fs::remove_file(self.json());
    }
}

/// A launch's log, for a row in the launcher.
pub struct Log {
    pub path: PathBuf,
    /// When it started and how it's doing: "2:14 PM · running".
    pub title: String,
    /// The last thing it said.
    pub last: String,
}

thread_local! {
    /// Oldest first.
    static LAUNCHES: RefCell<Vec<Launch>> = RefCell::default();
    static LISTENERS: RefCell<Vec<Rc<dyn Fn()>>> = RefCell::default();
    static MONITOR: RefCell<Option<gio::FileMonitor>> = RefCell::default();
    static TRIMMING: Cell<bool> = const { Cell::new(false) };
}

fn dir() -> PathBuf {
    state_dir().join("launches")
}

fn ended_dir() -> PathBuf {
    dir().join("ended")
}

fn now() -> i64 {
    glib::real_time() / 1_000_000
}

/// Runs `f` when a count or the logs change.
pub fn on_change(f: impl Fn() + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Rc::new(f)));
}

fn changed() {
    let listeners: Vec<_> = LISTENERS.with(|l| l.borrow().clone());
    listeners.iter().for_each(|f| f());
}

/// Picks up what an earlier run of the shell launched, and watches for exits.
pub fn watch() {
    if let Err(err) = std::fs::create_dir_all(ended_dir()) {
        eprintln!("eclipse-shell: launches won't be tracked: {}: {err}", ended_dir().display());
        return;
    }
    let mut found: Vec<Launch> = std::fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let mut launch: Launch = serde_json::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
            launch.stem = p.file_stem()?.to_string_lossy().into_owned();
            Some(launch)
        })
        .collect();
    found.sort_by_key(|l| l.started);
    LAUNCHES.with(|l| *l.borrow_mut() = found);
    // Quietly: what ended while no shell ran is old news, and may only have
    // failed because the session was ending.
    collect(false);
    check();
    trim_while_running();

    match gio::File::for_path(ended_dir()).monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
        Ok(monitor) => {
            monitor.connect_changed(|_, _, _, _| collect(true));
            MONITOR.with(|m| *m.borrow_mut() = Some(monitor));
        }
        Err(err) => eprintln!("eclipse-shell: cannot watch for apps ending: {err}"),
    }
}

/// How many launches of the app `id` are running.
pub fn count(id: &str) -> usize {
    LAUNCHES.with(|l| l.borrow().iter().filter(|l| l.id == id && l.code.is_none()).count())
}

/// The logs of the app `id`: what's running and what failed, newest first.
pub fn logs(id: &str) -> Vec<Log> {
    let launches: Vec<Launch> = LAUNCHES.with(|l| l.borrow().iter().rev().filter(|l| l.id == id).cloned().collect());
    launches
        .into_iter()
        .map(|l| {
            let state = l.code.map_or_else(|| "running".to_owned(), |code| format!("failed ({})", describe(code)));
            Log { path: l.log(), title: format!("{} · {state}", time(l.started)), last: last_line(&l.log()).unwrap_or_else(|| "Nothing logged".into()) }
        })
        .collect()
}

fn time(at: i64) -> String {
    let (Ok(at), Ok(now)) = (glib::DateTime::from_unix_local(at), glib::DateTime::now_local()) else { return String::new() };
    let clock = if config::get().clock_24h { "%H:%M" } else { "%-I:%M %p" };
    let format = if at.ymd() == now.ymd() { clock.to_owned() } else { format!("%b %-d, {clock}") };
    at.format(&format).map(String::from).unwrap_or_default()
}

/// Opens a log in the app for text files, or in less in a terminal, at its
/// end, when there's no such app.
pub fn view(log: &Path) {
    // Asked about as plain text: an empty log has a type of its own.
    if let Some(app) = gio::AppInfo::default_for_type("text/plain", false) {
        let context = gtk::gdk::Display::default().map(|d| d.app_launch_context());
        match app.launch(&[gio::File::for_path(log)], context.as_ref()) {
            Ok(()) => return,
            Err(err) => eprintln!("eclipse-shell: opening {} failed: {err}", log.display()),
        }
    }
    super::providers::packages::in_terminal(&format!("less -R +G {}", quote(&log.to_string_lossy())));
}

/// Has `run` start the shell command `cmd`, wrapped so it's tracked as a
/// launch of the app `id`.
pub fn start(id: &str, name: &str, icon: &str, cmd: &str, run: impl FnOnce(&str) -> Result<(), String>) -> Result<(), String> {
    let launch = Launch { id: id.to_owned(), name: name.to_owned(), icon: icon.to_owned(), started: now(), code: None, stem: format!("{}-{}", glib::real_time(), slug(id)) };
    if let Err(err) = std::fs::create_dir_all(ended_dir()).and_then(|()| launch.save()) {
        // Better started and not tracked than not started.
        eprintln!("eclipse-shell: can't track {name}: {err}");
        return run(cmd);
    }
    if let Err(err) = run(&wrap(cmd, &launch.log(), &ended_dir().join(&launch.stem))) {
        launch.delete();
        return Err(err);
    }
    LAUNCHES.with(|l| l.borrow_mut().push(launch));
    trim_while_running();
    changed();
    Ok(())
}

/// Says an app couldn't be started at all.
pub fn report(name: &str, icon: &str, err: &str) {
    eprintln!("eclipse-shell: launching {name} failed: {err}");
    notifications::post(0, &format!("{name} failed to start"), err, icon, notifications::Urgency::Critical);
}

/// `cmd` with its output going to `log`, and its exit code to `ended`.
fn wrap(cmd: &str, log: &Path, ended: &Path) -> String {
    let (log, ended) = (quote(&log.to_string_lossy()), ended.to_string_lossy());
    let (part, ended) = (quote(&format!("{ended}.part")), quote(&ended));
    // The trap keeps this sh around for the code when a signal meant for the
    // app reaches it too (`pkill -f`); unlike ignoring the signals, it isn't
    // passed on to the app. Appending lets the log be emptied while in use.
    format!("trap : HUP INT TERM; /bin/sh -c {} >>{log} 2>&1; echo $? >{part}; mv {part} {ended}", quote(cmd))
}

/// `text` as one word of a shell command.
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// An app id as part of a file name.
fn slug(id: &str) -> String {
    id.trim_end_matches(".desktop").chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).take(80).collect()
}

/// Takes in the exit codes that have arrived.
fn collect(notify: bool) {
    let mut any = false;
    for entry in std::fs::read_dir(ended_dir()).into_iter().flatten().flatten() {
        let stem = entry.file_name().to_string_lossy().into_owned();
        if stem.ends_with(".part") {
            continue;
        }
        // With a full disk the file can be empty.
        let code = std::fs::read_to_string(entry.path()).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        let _ = std::fs::remove_file(entry.path());
        any |= finish(&stem, code, notify);
    }
    if any {
        changed();
    }
}

fn finish(stem: &str, code: i32, notify: bool) -> bool {
    let taken = LAUNCHES.with(|l| {
        let mut l = l.borrow_mut();
        let at = l.iter().position(|l| l.stem == stem)?;
        Some(l.remove(at))
    });
    let Some(mut launch) = taken else { return false };
    if !failed(code) {
        launch.delete();
        return true;
    }
    launch.code = Some(code);
    let _ = launch.save();
    LAUNCHES.with(|l| {
        let mut l = l.borrow_mut();
        l.push(launch.clone());
        l.sort_by_key(|l| l.started);
        let failures: Vec<String> = l.iter().filter(|l| l.id == launch.id && l.code.is_some()).map(|l| l.stem.clone()).collect();
        let old = &failures[..failures.len().saturating_sub(KEPT_FAILURES)];
        l.retain(|l| {
            let keep = !old.contains(&l.stem);
            if !keep {
                l.delete();
            }
            keep
        });
    });
    if notify {
        let said = last_line(&launch.log());
        let body = said.map_or_else(|| format!("It gave no reason ({}).", describe(code)), |line| format!("{line} ({})", describe(code)));
        let log = launch.log();
        notifications::post_with_action(&headline(&launch.name, code, now() - launch.started), &body, &launch.icon, notifications::Urgency::Critical, "View log", move || view(&log));
    }
    true
}

/// The signal behind an exit code from sh, if one ended the program.
fn signal(code: i32) -> Option<i32> {
    (129..=192).contains(&code).then(|| code - 128)
}

/// Whether `code` is worth telling the user about: not when it went well, nor
/// when someone ended the app.
fn failed(code: i32) -> bool {
    code != 0 && !matches!(signal(code), Some(libc::SIGHUP | libc::SIGINT | libc::SIGKILL | libc::SIGTERM))
}

fn describe(code: i32) -> String {
    match signal(code) {
        Some(signal) => format!("signal {signal}"),
        None => format!("exit code {code}"),
    }
}

fn headline(name: &str, code: i32, seconds: i64) -> String {
    if signal(code).is_some() {
        format!("{name} crashed")
    } else if seconds < STARTING {
        format!("{name} failed to start")
    } else {
        format!("{name} quit with an error")
    }
}

/// Drops launches whose sh is gone without leaving an exit code, as when it
/// was killed outright.
pub fn check() {
    let waiting = || -> Vec<String> { LAUNCHES.with(|l| l.borrow().iter().filter(|l| l.code.is_none() && now() - l.started > SETTLING).map(|l| l.stem.clone()).collect()) };
    let before = waiting();
    if before.is_empty() {
        return;
    }
    glib::spawn_future_local(async move {
        // The sh's command names its files.
        let Some(running) = crate::command::output(&["ps", "-axww", "-o", "args="]).await.filter(|t| !t.trim().is_empty()) else { return };
        collect(true);
        let gone: Vec<String> = waiting().into_iter().filter(|stem| before.contains(stem) && !running.contains(stem.as_str())).collect();
        if gone.is_empty() {
            return;
        }
        LAUNCHES.with(|l| {
            l.borrow_mut().retain(|l| {
                let keep = !gone.contains(&l.stem);
                if !keep {
                    l.delete();
                }
                keep
            });
        });
        changed();
    });
}

/// Keeps the logs of running apps from growing without end.
fn trim_while_running() {
    let running = || -> Vec<PathBuf> { LAUNCHES.with(|l| l.borrow().iter().filter(|l| l.code.is_none()).map(Launch::log).collect()) };
    if running().is_empty() || TRIMMING.with(|t| t.replace(true)) {
        return;
    }
    glib::timeout_add_local(TRIM_EVERY, move || {
        let logs = running();
        for log in &logs {
            if std::fs::metadata(log).is_ok_and(|m| m.len() > MAX_LOG) {
                let _ = std::fs::OpenOptions::new().write(true).open(log).and_then(|f| f.set_len(0));
            }
        }
        if logs.is_empty() {
            TRIMMING.with(|t| t.set(false));
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
}

/// The last line with anything on it, without terminal colours, cut short if
/// it's long.
fn last_line(log: &Path) -> Option<String> {
    let mut file = std::fs::File::open(log).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(8 * 1024))).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    let tail = without_escapes(&String::from_utf8_lossy(&tail));
    let line = tail.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
    let mut short: String = line.chars().take(200).collect();
    if short.len() < line.len() {
        short.push('…');
    }
    Some(short)
}

/// `text` without ANSI escape sequences (ESC [ ... letter).
fn without_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.next() == Some('[') {
            chars.by_ref().find(|c| ('@'..='~').contains(c));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `cmd` wrapped; its exit code and log.
    fn run(name: &str, cmd: &str) -> (i32, PathBuf) {
        // The quote in the path is for the quoting.
        let dir = std::env::temp_dir().join(format!("eclipse-shell-test's-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (log, ended) = (dir.join("log"), dir.join("ended"));
        std::process::Command::new("/bin/sh").arg("-c").arg(wrap(cmd, &log, &ended)).stderr(std::process::Stdio::null()).status().unwrap();
        (std::fs::read_to_string(ended).unwrap().trim().parse().unwrap(), log)
    }

    #[test]
    fn records_how_it_ended() {
        let (code, log) = run("fine", "echo 'it'\\''s fine'");
        assert_eq!((code, last_line(&log).as_deref()), (0, Some("it's fine")));
        let (code, log) = run("error", "echo out; echo 'no display' >&2; exit 3");
        assert_eq!((code, last_line(&log).as_deref()), (3, Some("no display")));
        let (code, log) = run("missing", "eclipse-shell-no-such-program");
        assert_eq!(code, 127);
        assert!(last_line(&log).unwrap().contains("not found"));
        // Not even valid sh.
        assert_ne!(run("syntax", "echo 'unfinished").0, 0);
        assert_eq!(run("crash", "ulimit -c 0; kill -SEGV $$").0, 128 + libc::SIGSEGV);
    }

    #[test]
    fn a_signal_to_both_still_leaves_a_code() {
        // As `pkill -f` would: the wrapping sh first, then the app.
        let (code, _) = run("both", "kill -TERM $PPID; kill -TERM $$");
        assert_eq!(code, 128 + libc::SIGTERM);
        assert!(!failed(code));
    }

    #[test]
    fn says_what_happened() {
        assert!(!failed(0));
        assert!(failed(1) && failed(127) && failed(128 + libc::SIGSEGV));
        assert_eq!(headline("Files", 127, 0), "Files failed to start");
        assert_eq!(headline("Files", 1, 600), "Files quit with an error");
        assert_eq!(headline("Files", 128 + libc::SIGABRT, 0), "Files crashed");
        // Not a signal: some programs exit with 255.
        assert_eq!(describe(255), "exit code 255");
    }

    #[test]
    fn drops_colours() {
        assert_eq!(without_escapes("\u{1b}[1;31merror\u{1b}[0m: no"), "error: no");
    }
}
