//! The wallpaper the desktop shows, for surfaces that draw it themselves (the
//! power menu's hero, the overview's workspaces), and changing it.
//!
//! Setting one hands it to awww with a transition, then puts its palette on
//! the desktop. Each wallpaper keeps a palette (with its Tune palette
//! options, in wallust-tunes.json): the one showing when it was first set,
//! so a new wallpaper never changes the colours, until Walls' Tune palette
//! gives it wallust's colours for it. A palette goes to the file the shell
//! watches (wallust's colors.json), through `wallust cs` to the user's own
//! wallust templates and terminals, and to Hyprland's borders by a reload.
//! Sets run in order on one worker thread; a burst skips to the last.
//!
//! Live wallpapers are clips in ~/Pictures/livewalls. awww shows the clip's
//! first frame (its poster, cached) and a `eclipse-shell livewall` process
//! plays the clip over it (see [`crate::livewall`]); themes come from the
//! poster. What's set is recorded in ~/.local/state/eclipse-shell/wallpaper.
//! A new setup starts on Hyprland's default 2.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;

use gtk::{gio, glib};
use gtk4 as gtk;

use crate::hyprland;
use crate::theme::Rgba;

const EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mkv", "mov"];
const TRANSITION_DURATION: &str = "2.2";
const TRANSITION_FPS: &str = "144";
/// awww transitions a set picks from at random.
const TRANSITIONS: &[&[&str]] = &[
    &["--transition-type", "fade", "--transition-bezier", "0.65,0,0.35,1"],
    &["--transition-type", "wipe", "--transition-angle", "30", "--transition-bezier", "0.16,1,0.3,1", "--transition-step", "110"],
    &["--transition-type", "wave", "--transition-angle", "45", "--transition-wave", "25,35", "--transition-bezier", "0.76,0,0.24,1", "--transition-step", "90"],
    &["--transition-type", "center", "--transition-bezier", "0.22,1,0.36,1", "--transition-step", "100"],
    &["--transition-type", "grow", "--transition-pos", "bottom-left", "--transition-bezier", "0.16,1,0.3,1", "--transition-step", "90"],
    &["--transition-type", "outer", "--transition-bezier", "0.65,0,0.35,1", "--transition-step", "90"],
];

/// Where the wallpapers live.
pub fn dir() -> PathBuf {
    glib::home_dir().join("Pictures").join("Wallpapers")
}

/// Where the live wallpapers live.
pub fn live_dir() -> PathBuf {
    glib::home_dir().join("Pictures").join("livewalls")
}

fn has_extension(path: &Path, list: &[&str]) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| list.contains(&e.to_ascii_lowercase().as_str()))
}

pub fn is_video(path: &Path) -> bool {
    has_extension(path, VIDEO_EXTENSIONS)
}

/// Every image in [`dir`] and every clip in [`live_dir`], newest first by
/// the file's modification time (by name where those match).
pub fn list() -> Vec<PathBuf> {
    let read = |dir: PathBuf, kinds: &'static [&'static str]| std::fs::read_dir(dir).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())).filter(move |p| has_extension(p, kinds));
    let mut all: Vec<(Option<std::time::SystemTime>, PathBuf)> =
        read(dir(), EXTENSIONS).chain(read(live_dir(), VIDEO_EXTENSIONS)).map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).ok(), p)).collect();
    all.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    all.into_iter().map(|(_, p)| p).collect()
}

/// Hyprland's own wallpapers, the ones it draws when nothing covers it, so
/// the switcher can go back to them. Not in [`list`]: never shuffled to or
/// offered for deletion.
pub fn defaults() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(DEFAULTS_DIR)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.starts_with("wall")) && has_extension(p, EXTENSIONS))
        .collect();
    out.sort();
    out
}

const DEFAULTS_DIR: &str = "/usr/local/share/hypr";

/// The wallpaper a new setup starts on: Hyprland's default 2.
fn first() -> PathBuf {
    Path::new(DEFAULTS_DIR).join("wall2.png")
}

pub fn is_default(path: &Path) -> bool {
    path.starts_with(DEFAULTS_DIR)
}

/// A wallpaper's name to show: its file name, or Hyprland's own by number.
pub fn display_name(path: &Path) -> String {
    let stem = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if is_default(path) { format!("Hyprland default {}", stem.trim_start_matches("wall")) } else { stem }
}

/// A wallpaper's full size, without decoding it.
pub fn size(path: &Path) -> Option<(i32, i32)> {
    if is_video(path) {
        return crate::livewall::probe(path).map(|(w, h, _)| (w as i32, h as i32));
    }
    gtk::gdk_pixbuf::Pixbuf::file_info(path).map(|(_, w, h)| (w, h))
}

/// A still of a clip's first frame, made once and cached by path and mtime.
/// Runs ffmpeg, so call it off the main thread.
pub fn poster(clip: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let mtime = std::fs::metadata(clip).and_then(|m| m.modified()).ok();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (clip, mtime).hash(&mut hasher);
    let cache = posters_dir();
    let out = cache.join(format!("{:016x}.png", hasher.finish()));
    if out.is_file() {
        return Some(out);
    }
    std::fs::create_dir_all(&cache).ok()?;
    let made = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(clip)
        .args(["-frames:v", "1"])
        .arg(&out)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    made.then_some(out)
}

fn posters_dir() -> PathBuf {
    glib::user_cache_dir().join("eclipse-shell").join("posters")
}

/// The image to draw or theme from: the poster for a clip, else the path.
pub fn still(path: &Path) -> Option<PathBuf> {
    if is_video(path) { poster(path) } else { Some(path.to_owned()) }
}

/// What's set, as recorded when it was set.
pub fn recorded() -> Option<PathBuf> {
    let text = std::fs::read_to_string(state_dir().join("wallpaper")).ok()?;
    let path = PathBuf::from(text.trim());
    path.is_file().then_some(path)
}

fn livewall_pid_file() -> PathBuf {
    state_dir().join("livewall.pid")
}

/// The running live wallpaper process, checked by name so a reused pid
/// is never mistaken for it.
fn livewall_pid() -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(livewall_pid_file()).ok()?.trim().parse().ok()?;
    let out = Command::new("ps").args(["-o", "command=", "-p", &pid.to_string()]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).contains("livewall").then_some(pid)
}

fn stop_livewall() {
    if let Some(pid) = livewall_pid() {
        // SAFETY: signalling a pid just checked to be our live wallpaper.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let _ = std::fs::remove_file(livewall_pid_file());
}

fn start_livewall(clip: &Path) {
    let Ok(exe) = crate::exe() else { return };
    let Ok(mut child) = Command::new(exe).arg("livewall").arg(clip).stdin(Stdio::null()).stdout(Stdio::null()).spawn() else { return };
    let _ = std::fs::create_dir_all(state_dir());
    let _ = std::fs::write(livewall_pid_file(), child.id().to_string());
    // Reap it when it ends, so it doesn't linger as a zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// At startup: plays the live wallpaper again if one was set and nothing
/// plays it. awww restores the still by itself.
pub fn resume() {
    hyprland::keep(|| hyprland::eval(&format!("hl.layer_rule({{ name = \"{0}-fade\", match = {{ namespace = \"^{0}$\" }}, animation = \"fade\" }})", crate::livewall::NAMESPACE)));
    std::thread::spawn(|| {
        if !state_dir().join("wallpaper").exists() {
            start_on_first();
        }
        if let Some(clip) = recorded().filter(|p| is_video(p)) {
            if livewall_pid().is_none() {
                start_livewall(&clip);
            }
        }
        // No palette yet (it's only written when a wallpaper is set): make
        // one for what's showing, so the shell isn't left on its fallback.
        if !crate::theme::wallust_path().exists() {
            if let Some(path) = recorded() {
                theme_from(&path);
            }
        }
        backfill_schemes();
    });
}

/// A new setup: nothing set yet, and awww (once its daemon answers) shows
/// no image of its own, so Hyprland's own random pick shows through. Puts
/// [`first`] on instead, keeping the colours. Runs on a worker thread.
fn start_on_first() {
    let first = first();
    if !first.is_file() {
        return;
    }
    // awww-daemon starts with the shell; give it a few seconds to come up.
    for _ in 0..20 {
        match Command::new("awww").arg("query").stderr(Stdio::null()).output() {
            Ok(out) if out.status.success() => {
                if !String::from_utf8_lossy(&out.stdout).contains("image: ") {
                    set_with(&first, false);
                }
                return;
            }
            Ok(_) => std::thread::sleep(std::time::Duration::from_millis(250)),
            Err(_) => return,
        }
    }
}

thread_local! {
    static LISTENERS: std::cell::RefCell<Vec<Box<dyn Fn()>>> = std::cell::RefCell::default();
}

/// Runs `f` on the main thread each time the shell sets a wallpaper, so a
/// surface that draws it can decode the new one before it's next opened.
pub fn on_change(f: impl Fn() + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

fn changed() {
    glib::MainContext::default().invoke(|| LISTENERS.with(|l| l.borrow().iter().for_each(|f| f())));
}

/// The image on screen as a file to draw: what awww shows, else the still
/// of what was recorded (awww answers with a colour before it shows an image).
pub async fn shown() -> Option<PathBuf> {
    if let Some(path) = current().await {
        return Some(PathBuf::from(path));
    }
    gio::spawn_blocking(|| recorded().and_then(|p| still(&p))).await.ok().flatten()
}

/// The dominant hue (0..360) of decoded BGRA pixels, or None for a mostly
/// grey image: a mean of the hues weighted by how vivid each pixel is.
pub fn hue(data: &[u8]) -> Option<f64> {
    let (mut x, mut y, mut weight, mut count) = (0.0, 0.0, 0.0, 0.0);
    for p in data.chunks_exact(4).step_by(3) {
        let (b, g, r) = (f64::from(p[0]) / 255.0, f64::from(p[1]) / 255.0, f64::from(p[2]) / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let delta = max - min;
        count += 1.0;
        if delta < 0.04 || max < 0.12 {
            continue;
        }
        let h = if max == r {
            60.0 * ((g - b) / delta).rem_euclid(6.0)
        } else if max == g {
            60.0 * ((b - r) / delta + 2.0)
        } else {
            60.0 * ((r - g) / delta + 4.0)
        };
        let w = (delta / max) * max;
        let rad = h.to_radians();
        x += rad.cos() * w;
        y += rad.sin() * w;
        weight += w;
    }
    // Too little colour overall to call it anything but grey.
    if count == 0.0 || weight / count < 0.08 {
        return None;
    }
    Some(y.atan2(x).to_degrees().rem_euclid(360.0))
}

fn state_dir() -> PathBuf {
    glib::user_state_dir().join("eclipse-shell")
}

/// Shows `path` and themes the desktop from it.
pub fn set(path: &Path) {
    set_with(path, true);
}

/// Shows `path`; with `theme` false the colours stay as they are.
pub fn set_with(path: &Path, theme: bool) {
    static WORKER: OnceLock<mpsc::Sender<(PathBuf, bool)>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(PathBuf, bool)>();
        std::thread::spawn(move || {
            while let Ok(mut job) = rx.recv() {
                // A burst of picks: only the last one matters.
                while let Ok(newer) = rx.try_recv() {
                    job = newer;
                }
                apply(&job.0, job.1);
            }
        });
        tx
    });
    let _ = worker.send((path.to_owned(), theme));
}

/// Runs on the worker thread.
fn apply(path: &Path, theme: bool) {
    let Some(still) = still(path) else {
        eprintln!("eclipse-shell: no still for {}", path.display());
        return;
    };
    let transition = TRANSITIONS[glib::random_int_range(0, TRANSITIONS.len() as i32) as usize];
    let shown = Command::new("awww")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .arg("img")
        .arg(&still)
        .args(transition)
        .args(["--transition-duration", TRANSITION_DURATION, "--transition-fps", TRANSITION_FPS])
        .status()
        .is_ok_and(|s| s.success());
    if !shown {
        eprintln!("eclipse-shell: awww could not show {}", path.display());
        return;
    }
    stop_livewall();
    if is_video(path) {
        start_livewall(path);
    }
    let _ = std::fs::create_dir_all(state_dir());
    let _ = std::fs::write(state_dir().join("wallpaper"), format!("{}\n", path.display()));
    changed();
    if theme {
        theme_from(path);
    }
}

/// Themes the desktop for `path` from the palette it keeps. One set for the
/// first time keeps the palette showing, so setting a wallpaper never
/// changes the colours by itself; only Walls' Tune palette gives one new
/// colours. Runs on a worker thread.
fn theme_from(path: &Path) {
    let mut record = tunes().get(&path.display().to_string()).cloned().unwrap_or_else(|| serde_json::json!({}));
    let showing = std::fs::read_to_string(crate::theme::wallust_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).and_then(|j| parse_scheme(&j));
    if let Some(kept) = parse_scheme(&record["scheme"]) {
        if showing.is_none_or(|s| s.json != kept.json) {
            apply_scheme(&kept);
        }
        return;
    }
    let (scheme, changed) = match showing {
        // First set: it takes the palette showing, which stays.
        Some(s) if !is_tuned(&record) => (s, false),
        // Tuned before tunes kept their colours, or no palette at all yet:
        // wallust's pick.
        _ => match scheme(path, &tune_args(&record)) {
            Some(s) => (s, true),
            None => return,
        },
    };
    record["scheme"] = scheme.json.clone();
    save_tune(path, Some(record));
    if changed {
        apply_scheme(&scheme);
    }
}

/// Whether `record` holds Tune palette's options, not only a palette taken
/// on a first set.
fn is_tuned(record: &serde_json::Value) -> bool {
    ["palette", "colorspace", "backend", "saturation", "threshold", "contrast"].iter().any(|k| record.get(k).is_some())
}

/// Puts `scheme` on the desktop: the palette the shell watches, and through
/// `wallust cs` the user's own templates (kitty and the like) and terminals,
/// then Hyprland's borders. Runs on a worker thread.
fn apply_scheme(scheme: &Scheme) {
    let json = &scheme.json;
    let field = |k: &str| (k.to_owned(), json[k].clone());
    let special: serde_json::Map<_, _> = ["background", "foreground", "cursor"].into_iter().map(field).collect();
    let colors: serde_json::Map<_, _> = (0..16).map(|i| field(&format!("color{i}"))).collect();
    let pywal = serde_json::json!({ "special": special, "colors": colors });
    let file = glib::user_cache_dir().join("eclipse-shell").join("wallust").join("applied.json");
    let quiet = |program: &str| {
        let mut command = Command::new(program);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        command
    };
    if file.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&file, pywal.to_string()).is_ok() {
        let _ = quiet("wallust").arg("cs").arg(&file).args(["-f", "pywal", "-q"]).status();
    }
    let palette = crate::theme::wallust_path();
    if palette.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) {
        let _ = std::fs::write(&palette, serde_json::to_string_pretty(json).unwrap_or_default());
    }
    let _ = quiet("hyprctl").args(["reload", "config-only"]).status();
}

/// The palette template: wallust's colours as JSON.
fn palette_template() -> String {
    let mut keys = vec!["background".to_owned(), "foreground".to_owned(), "cursor".to_owned()];
    keys.extend((0..16).map(|i| format!("color{i}")));
    let fields: Vec<String> = keys.iter().map(|k| format!("  \"{k}\": \"{{{{{k}}}}}\"")).collect();
    format!("{{\n{}\n}}\n", fields.join(",\n"))
}

/// Runs `wallust run` on `still` with `args` through a config of the shell's
/// own in `dir`: the user's wallust.toml settings (backend, palette and the
/// like) and one template, the palette as JSON, written to `target`. The
/// user's templates and hooks don't run, nor terminal sequences. wallust's
/// cache is the usual one, so a preview and the real thing agree: its
/// results for a picture can depend on what it cached first. Runs on a
/// worker thread.
fn run_wallust(still: &Path, args: &[String], dir: &Path, target: &Path) -> bool {
    let templates = dir.join("templates");
    let user = std::fs::read_to_string(glib::user_config_dir().join("wallust").join("wallust.toml")).unwrap_or_default();
    // The top-level settings: everything before the first table.
    let settings: String = user.lines().take_while(|l| !l.trim_start().starts_with('[')).map(|l| format!("{l}\n")).collect();
    let target = serde_json::to_string(&target.display().to_string()).unwrap_or_default();
    let config = format!("{settings}\n[templates]\neclipse = {{ template = \"colors.json\", target = {target} }}\n");
    let written = std::fs::create_dir_all(&templates).is_ok() && std::fs::write(dir.join("wallust.toml"), config).is_ok() && std::fs::write(templates.join("colors.json"), palette_template()).is_ok();
    written
        && Command::new("wallust")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .arg("run")
            .arg(still)
            .args(["-s", "-q", "--no-hooks", "-d"])
            .arg(dir)
            .args(args)
            .status()
            .is_ok_and(|s| s.success())
}

/// A palette: the background and the 16 colours, and all of it (foreground
/// and cursor too) as the palette template writes it, as kept with a
/// wallpaper.
pub struct Scheme {
    pub background: Rgba,
    pub colours: Vec<Rgba>,
    pub json: serde_json::Value,
}

/// A palette as the template writes it; None unless it's whole.
fn parse_scheme(json: &serde_json::Value) -> Option<Scheme> {
    let colour = |key: &str| json.get(key)?.as_str().and_then(Rgba::hex);
    let colours: Vec<Rgba> = (0..16).map_while(|i| colour(&format!("color{i}"))).collect();
    (colours.len() == 16 && colour("foreground").is_some() && colour("cursor").is_some()).then_some(())?;
    Some(Scheme { background: colour("background")?, colours, json: json.clone() })
}

/// The scheme wallust picks for `path` with `args`, without touching the
/// desktop. Runs on a worker thread.
pub fn scheme(path: &Path, args: &[String]) -> Option<Scheme> {
    static RUNS: AtomicU32 = AtomicU32::new(0);
    let still = still(path)?;
    let run = format!("preview-{}-{}", std::process::id(), RUNS.fetch_add(1, Ordering::Relaxed));
    let dir = glib::user_cache_dir().join("eclipse-shell").join("wallust").join(run);
    let target = dir.join("colors.json");
    let text = run_wallust(&still, args, &dir, &target).then(|| std::fs::read_to_string(&target).ok()).flatten();
    let _ = std::fs::remove_dir_all(&dir);
    parse_scheme(&serde_json::from_str(&text?).ok()?)
}

/// Where each wallpaper's palette and Tune palette options are kept.
pub fn tunes_file() -> PathBuf {
    state_dir().join("wallust-tunes.json")
}

/// Every saved tune, by wallpaper path.
pub fn tunes() -> serde_json::Map<String, serde_json::Value> {
    std::fs::read_to_string(tunes_file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Saves (or with None, forgets) what `path` keeps: Tune palette's options
/// (palette, colorspace, backend, saturation, threshold, contrast) if it was
/// tuned, and its palette ("scheme").
pub fn save_tune(path: &Path, tune: Option<serde_json::Value>) {
    let mut all = tunes();
    let key = path.display().to_string();
    match tune {
        Some(t) => all.insert(key, t),
        None => all.remove(&key),
    };
    let _ = std::fs::create_dir_all(state_dir());
    let _ = std::fs::write(tunes_file(), serde_json::to_string_pretty(&all).unwrap_or_default());
}

/// The 16 colours each wallpaper keeps, by path: those it took when first
/// set, or Tune palette gave it. One never set has none.
pub fn kept_colours() -> HashMap<PathBuf, Vec<Rgba>> {
    tunes().into_iter().filter_map(|(path, t)| Some((PathBuf::from(path), parse_scheme(&t["scheme"])?.colours))).collect()
}

/// Works out the palettes of tunes saved before tunes kept them, so they
/// show on previews before they're next set. Runs on a worker thread.
fn backfill_schemes() {
    for (key, mut t) in tunes().into_iter().filter(|(_, t)| is_tuned(t) && parse_scheme(&t["scheme"]).is_none()) {
        let path = PathBuf::from(key);
        if let Some(scheme) = path.is_file().then(|| scheme(&path, &tune_args(&t))).flatten() {
            t["scheme"] = scheme.json;
            save_tune(&path, Some(t));
        }
    }
}

/// The `wallust run` flags of Tune palette's options in `t`; those not
/// chosen are left to the wallust config.
pub fn tune_args(t: &serde_json::Value) -> Vec<String> {
    // Enum values are short lowercase words; anything else is ignored.
    let name = |key: &str| t[key].as_str().filter(|v| !v.is_empty() && v.len() <= 32 && v.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())).map(str::to_owned);
    let percent = |key: &str| t[key].as_i64().filter(|v| (1..=100).contains(v)).map(|v| v.to_string());
    let mut args = Vec::new();
    for (flag, value) in [("-p", name("palette")), ("-c", name("colorspace")), ("-b", name("backend")), ("--saturation", percent("saturation")), ("-t", percent("threshold"))] {
        if let Some(v) = value {
            args.push(flag.to_owned());
            args.push(v);
        }
    }
    if t["contrast"].as_bool() == Some(true) {
        args.push("-k".to_owned());
    }
    args
}

/// Moves on to the next wallpaper from a shuffled bag, so each shows once
/// per round.
pub fn next() {
    let bag_file = state_dir().join("wallpaper-bag");
    let current = recorded().map(|p| p.display().to_string()).unwrap_or_default();
    let mut bag: Vec<PathBuf> = std::fs::read_to_string(&bag_file).unwrap_or_default().lines().map(PathBuf::from).filter(|p| p.is_file()).collect();
    if bag.is_empty() {
        bag = list();
        for i in (1..bag.len()).rev() {
            bag.swap(i, glib::random_int_range(0, i as i32 + 1) as usize);
        }
        // Don't start the new round with what's showing.
        if bag.len() > 1 && bag[0].to_str() == Some(current.as_str()) {
            let first = bag.remove(0);
            bag.push(first);
        }
    }
    if bag.is_empty() {
        return;
    }
    let pick = bag.remove(0);
    let _ = std::fs::create_dir_all(state_dir());
    let _ = std::fs::write(&bag_file, bag.iter().map(|p| format!("{}\n", p.display())).collect::<String>());
    set(&pick);
}

/// Decodes an image scaled to `height` device pixels tall, as cairo ARGB32
/// (premultiplied BGRA) rows. Runs on a worker thread.
pub fn decode_scaled(path: &str, height: i32) -> Option<(Vec<u8>, i32, i32)> {
    let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, -1, height, true).ok()?;
    Some(to_cairo(&pixbuf))
}

/// [`decode_scaled`] through a disk cache of scaled copies, kept by path,
/// mtime and height: a big picture (Hyprland's own are 8K PNGs) is decoded
/// at full size once, then read back small. Runs on a worker thread.
pub fn decode_scaled_cached(path: &Path, height: i32) -> Option<(Vec<u8>, i32, i32)> {
    use std::hash::{Hash, Hasher};
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (path, mtime, height).hash(&mut hasher);
    let dir = glib::user_cache_dir().join("eclipse-shell").join("scaled");
    let copy = dir.join(format!("{:016x}.png", hasher.finish()));
    if let Some(decoded) = copy.to_str().filter(|_| copy.is_file()).and_then(|c| decode_scaled(c, height)) {
        return Some(decoded);
    }
    let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, -1, height, true).ok()?;
    if std::fs::create_dir_all(&dir).is_ok() {
        // Written aside and moved in, so a reader never sees half a file.
        let partial = copy.with_extension("part");
        if pixbuf.savev(&partial, "png", &[("compression", "1")]).is_ok() {
            let _ = std::fs::rename(&partial, &copy);
        } else {
            let _ = std::fs::remove_file(&partial);
        }
    }
    Some(to_cairo(&pixbuf))
}

/// A pixbuf as cairo ARGB32 (premultiplied BGRA) rows.
fn to_cairo(pixbuf: &gtk::gdk_pixbuf::Pixbuf) -> (Vec<u8>, i32, i32) {
    let (w, h) = (pixbuf.width(), pixbuf.height());
    let (stride, channels) = (pixbuf.rowstride() as usize, pixbuf.n_channels() as usize);
    let bytes = pixbuf.read_pixel_bytes();
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        let row = &bytes[y * stride..];
        for x in 0..w as usize {
            let p = &row[x * channels..];
            let a = if channels == 4 { u32::from(p[3]) } else { 255 };
            let pre = |c: u8| ((u32::from(c) * a + 127) / 255) as u8;
            out.extend_from_slice(&[pre(p[2]), pre(p[1]), pre(p[0]), a as u8]);
        }
    }
    (out, w, h)
}

/// The wallpaper on screen: what awww shows, or the clip it's the poster
/// of. What was recorded only when awww can't say, since something other
/// than the shell (awww itself, a script) may have set the picture since.
pub async fn on_screen() -> Option<PathBuf> {
    let recorded = recorded();
    let Some(shown) = current().await.map(PathBuf::from) else { return recorded };
    match recorded {
        Some(clip) if is_video(&clip) && shown.starts_with(posters_dir()) => Some(clip),
        _ => Some(shown),
    }
}

/// The image on screen: a clip's poster while a live wallpaper plays.
pub async fn current() -> Option<String> {
    let process = gio::Subprocess::newv(&["awww", "query"].map(std::ffi::OsStr::new), gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE).ok()?;
    let (stdout, _) = process.communicate_utf8_future(None).await.ok()?;
    // ": eDP-1: 1920x1200, scale: 1.5, currently displaying: image: /path"
    stdout?.lines().find_map(|l| l.split("image: ").nth(1)).map(|p| p.trim().to_owned())
}
