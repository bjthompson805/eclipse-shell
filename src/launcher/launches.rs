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
//!
//! An app that's already running often opens the window itself, and what was
//! launched ends at once (a second Chromium). Such a launch counts for as
//! long as its window is open; the first one, for as long as it has a window
//! that isn't another launch's, or has none at all.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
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
/// How often, and how many times, to look for the window of a launch that
/// left it to an app already running.
const LOOK_EVERY: Duration = Duration::from_millis(250);
const LOOKS: usize = 20;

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
    /// The window an app already running opened for it.
    #[serde(default)]
    window: Option<Window>,
    /// What its files are called.
    #[serde(skip)]
    stem: String,
    /// The windows there were before it; None if an earlier shell started it.
    #[serde(skip)]
    before: Option<Vec<Window>>,
    /// Its process has ended, well.
    #[serde(skip)]
    handed_over: bool,
    /// All its windows are other launches'.
    #[serde(skip)]
    spent: bool,
}

/// An open window: Hyprland's address, which can be reused, and whose it is.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Window {
    address: String,
    pid: i64,
    class: String,
}

/// The windows open now; None if Hyprland doesn't say.
fn windows() -> Option<Vec<Window>> {
    let clients: Vec<serde_json::Value> = serde_json::from_str(&crate::hyprland::request("j/clients").ok()?).ok()?;
    let window = |c: &serde_json::Value| Some(Window { address: c["address"].as_str()?.to_owned(), pid: c["pid"].as_i64()?, class: c["initialClass"].as_str()?.to_owned() });
    Some(clients.iter().filter(|c| c["mapped"].as_bool() != Some(false)).filter_map(window).collect())
}

/// Whether windows of `class` are the app `id`'s, going by its names.
fn names_app(id: &str, class: &str) -> bool {
    let stem = id.trim_end_matches(".desktop");
    let wm_class = gio_unix::DesktopAppInfo::new(id).and_then(|a| a.startup_wm_class());
    let names = [Some(stem), stem.rsplit('.').next(), wm_class.as_deref()];
    !class.is_empty() && names.into_iter().flatten().any(|name| name.eq_ignore_ascii_case(class))
}

/// Every process there is, for [`owners`] and to see what's still running.
async fn processes() -> Option<String> {
    // BSD's ps takes all that follows a = as the header, commas too.
    crate::command::output(&["ps", "-axww", "-o", "pid=", "-o", "ppid=", "-o", "args="]).await.filter(|t| !t.trim().is_empty())
}

/// Which of the launches `stems` each process came from: the sh wrapped
/// around a launch names its files, and the app's processes are below it.
fn owners(processes: &str, stems: &[String]) -> HashMap<i64, String> {
    let mut parents = HashMap::new();
    let mut owners = HashMap::new();
    for line in processes.lines() {
        let mut words = line.split_whitespace();
        let mut number = || words.next()?.parse::<i64>().ok();
        let (Some(pid), Some(parent)) = (number(), number()) else { continue };
        parents.insert(pid, parent);
        if let Some(stem) = stems.iter().find(|s| line.contains(s.as_str())) {
            owners.insert(pid, stem.clone());
        }
    }
    let above = |mut pid: i64| {
        // Bounded, should the listing have caught a pid being reused.
        for _ in 0..64 {
            if let Some(stem) = owners.get(&pid) {
                return Some(stem.clone());
            }
            pid = *parents.get(&pid)?;
        }
        None
    };
    parents.keys().filter_map(|&pid| Some((pid, above(pid)?))).collect()
}

impl Launch {
    /// Running, as far as anyone can see.
    fn counts(&self) -> bool {
        self.code.is_none() && !self.spent
    }

    /// Whether its own process should be there.
    fn has_process(&self) -> bool {
        self.code.is_none() && self.window.is_none() && !self.handed_over
    }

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
    LAUNCHES.with(|l| l.borrow().iter().filter(|l| l.id == id && l.counts()).count())
}

/// The logs of the app `id`: what's running and what failed, newest first.
pub fn logs(id: &str) -> Vec<Log> {
    let launches: Vec<Launch> = LAUNCHES.with(|l| l.borrow().iter().rev().filter(|l| l.id == id).cloned().collect());
    launches
        .into_iter()
        .map(|l| {
            let state = l.code.map_or_else(|| "running".to_owned(), |code| format!("failed ({})", describe(code)));
            Log { path: l.log(), title: format!("{} · {state}", time(l.started)) }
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
    let launch = Launch {
        id: id.to_owned(),
        name: name.to_owned(),
        icon: icon.to_owned(),
        started: now(),
        code: None,
        window: None,
        stem: format!("{}-{}", glib::real_time(), slug(id)),
        before: windows(),
        handed_over: false,
        spent: false,
    };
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
        // So soon, it may have left its window to an app already running.
        if code == 0 && l[at].before.is_some() && now() - l[at].started <= SETTLING {
            l[at].handed_over = true;
            find_window(stem.to_owned());
            return None;
        }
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

/// Looks for the window an app already running opens for the launch `stem`,
/// whose own process has ended, and drops the launch if there's none.
fn find_window(stem: String) {
    glib::spawn_future_local(async move {
        for _ in 0..LOOKS {
            if let Some(window) = new_window(&stem).await {
                LAUNCHES.with(|l| {
                    if let Some(l) = l.borrow_mut().iter_mut().find(|l| l.stem == stem) {
                        l.window = Some(window);
                        let _ = l.save();
                    }
                });
                return changed();
            }
            glib::timeout_future(LOOK_EVERY).await;
        }
        drop_launches(&[stem]);
        changed();
    });
}

/// A window opened since the launch `stem` that is its app's, and no other
/// launch's: by its class, or by coming from another launch of the app.
async fn new_window(stem: &str) -> Option<Window> {
    let open = windows()?;
    let (id, fresh, siblings) = LAUNCHES.with(|l| {
        let l = l.borrow();
        let launch = l.iter().find(|l| l.stem == stem)?;
        let before = launch.before.as_ref()?;
        let fresh: Vec<Window> = open.into_iter().filter(|w| !before.contains(w) && !l.iter().any(|l| l.window.as_ref() == Some(w))).collect();
        let siblings: Vec<String> = l.iter().filter(|l| l.id == launch.id && l.has_process()).map(|l| l.stem.clone()).collect();
        Some((launch.id.clone(), fresh, siblings))
    })?;
    if let Some(window) = fresh.iter().find(|w| names_app(&id, &w.class)) {
        return Some(window.clone());
    }
    if fresh.is_empty() || siblings.is_empty() {
        return None;
    }
    let owners = owners(&processes().await?, &siblings);
    let found = fresh.into_iter().find(|w| owners.contains_key(&w.pid))?;
    // Another launch may have taken it meanwhile.
    LAUNCHES.with(|l| !l.borrow().iter().any(|l| l.window.as_ref() == Some(&found))).then_some(found)
}

fn drop_launches(stems: &[String]) {
    LAUNCHES.with(|l| {
        l.borrow_mut().retain(|l| {
            let keep = !stems.contains(&l.stem);
            if !keep {
                l.delete();
            }
            keep
        });
    });
}

/// Brings the counts up to date with what's running and which windows are
/// open. Drops launches whose window has closed, or whose sh is gone without
/// leaving an exit code, as when it was killed outright.
pub fn check() {
    let running = || -> Vec<Launch> { LAUNCHES.with(|l| l.borrow().iter().filter(|l| l.code.is_none()).cloned().collect()) };
    let before: Vec<String> = running().into_iter().map(|l| l.stem).collect();
    if before.is_empty() {
        return;
    }
    glib::spawn_future_local(async move {
        let Some(processes) = processes().await else { return };
        collect(true);
        let open = windows();
        // Only what was there before the listing was made.
        let running: Vec<Launch> = running().into_iter().filter(|l| before.contains(&l.stem)).collect();
        let closed = |w: &Window| open.as_ref().is_some_and(|open| !open.contains(w));
        let gone: Vec<String> = running
            .iter()
            .filter(|l| match &l.window {
                Some(window) => closed(window),
                None => l.has_process() && now() - l.started > SETTLING && !processes.contains(l.stem.as_str()),
            })
            .map(|l| l.stem.clone())
            .collect();
        drop_launches(&gone);

        let with_process: Vec<String> = running.iter().filter(|l| l.has_process()).map(|l| l.stem.clone()).collect();
        let owners = owners(&processes, &with_process);
        let mut any = !gone.is_empty();
        LAUNCHES.with(|l| {
            let mut l = l.borrow_mut();
            let taken: Vec<Window> = l.iter().filter_map(|l| l.window.clone()).collect();
            for launch in l.iter_mut().filter(|l| with_process.contains(&l.stem)) {
                let own: Vec<&Window> = open.iter().flatten().filter(|w| owners.get(&w.pid) == Some(&launch.stem)).collect();
                let spent = !own.is_empty() && own.iter().all(|w| taken.contains(w));
                any |= launch.spent != spent;
                launch.spent = spent;
            }
        });
        if any {
            changed();
        }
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
    fn processes_belong_to_the_launch_above_them() {
        let listing = "    1     0 /sbin/init\n  10     1 /bin/sh -c trap; app >>/x/111-app.log\n  11    10 app\n  12    11 app --type=renderer\n  20     1 /bin/sh -c trap; app >>/x/222-app.log\n  21    20 app\n  30     1 app\n";
        let owners = owners(listing, &["111-app".to_owned(), "222-app".to_owned()]);
        assert_eq!(owners.get(&12).map(String::as_str), Some("111-app"));
        assert_eq!(owners.get(&21).map(String::as_str), Some("222-app"));
        assert_eq!(owners.get(&30), None);
        assert_eq!(owners.get(&1), None);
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
