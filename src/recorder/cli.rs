//! `eclipse-shell record`, run in the calling process:
//!
//!   eclipse-shell record [--region [WxH+X+Y]] [--desktop-audio] [--mic]
//!   eclipse-shell record stop | status | info
//!
//! Start records the focused monitor, or a region (slurp picks one when none
//! is given). The recording itself is `eclipse-shell record capture`, run in
//! a process group of its own so it outlives this command and whoever ran
//! it: it takes the monitor's frames through ext-image-copy-capture
//! ([`super::grab`]) and feeds them to ffmpeg, with desktop audio and the mic
//! from parec, mixed when both are asked for. Settings come from the
//! recorder's settings (Eclipse Shell Recorder; env vars override).
//!
//! Stop sends the capture process SIGINT; it finishes the file and says so.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gtk::glib;
use gtk4 as gtk;

use super::{recordings_dir, settings, valid_geometry, Settings};

fn pid_path() -> PathBuf {
    glib::user_runtime_dir().join("eclipse-shell").join("recording.pid")
}

/// The capture process's pid, while it runs.
fn recording_pid() -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(pid_path()).ok()?.trim().parse().ok()?;
    // SAFETY: signal 0 only asks whether the process exists.
    (pid > 0 && unsafe { libc::kill(pid, 0) } == 0).then_some(pid)
}

/// Whether a recording is running.
pub fn running() -> bool {
    recording_pid().is_some()
}

fn notify(args: &[&str]) {
    let _ = Command::new("notify-send").arg("-a").arg("Eclipse Shell Recorder").args(args).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn render_node() -> Option<String> {
    if let Some(d) = std::env::var("ECLIPSE_SHELL_SCREENRECORD_DEVICE").ok().filter(|d| !d.is_empty()) {
        return Some(d);
    }
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri").into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("renderD"))).collect();
    nodes.sort();
    nodes.first().map(|p| p.display().to_string())
}

/// The hardware and software encoders for a codec.
fn hw_codec(codec: &str) -> &'static str {
    match codec {
        "hevc" => "hevc_vaapi",
        "av1" => "av1_vaapi",
        _ => "h264_vaapi",
    }
}

fn sw_codec(codec: &str) -> &'static str {
    match codec {
        "hevc" => "libx265",
        "av1" => "libsvtav1",
        _ => "libx264",
    }
}

/// Quality as VAAPI's qp and the software crf (lower is crisper); SVT-AV1's
/// crf scale runs higher for the same look.
fn qp_for(quality: &str) -> u32 {
    match quality {
        "ultra" => 16,
        "very_high" => 20,
        "high" => 24,
        _ => 28,
    }
}

fn crf_for(quality: &str, codec: &str) -> u32 {
    let c = match quality {
        "ultra" => 17,
        "very_high" => 20,
        "high" => 23,
        _ => 28,
    };
    if codec == "av1" { c + 10 } else { c }
}

fn monitors() -> Vec<serde_json::Value> {
    Command::new("hyprctl").args(["monitors", "-j"]).stderr(Stdio::null()).output().ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default()
}

fn focused_output() -> Option<String> {
    let monitors = monitors();
    let name = |m: &serde_json::Value| m["name"].as_str().map(str::to_owned);
    monitors.iter().find(|m| m["focused"].as_bool() == Some(true)).and_then(name).or_else(|| monitors.first().and_then(name))
}

/// The monitor holding logical point (x, y).
fn monitor_at(monitors: &[serde_json::Value], x: f64, y: f64) -> Option<&serde_json::Value> {
    monitors.iter().find(|m| {
        let (mx, my, s) = (m["x"].as_f64().unwrap_or(0.0), m["y"].as_f64().unwrap_or(0.0), m["scale"].as_f64().unwrap_or(1.0));
        let (mw, mh) = (m["width"].as_f64().unwrap_or(0.0) / s, m["height"].as_f64().unwrap_or(0.0) / s);
        x >= mx && x < mx + mw && y >= my && y < my + mh
    })
}

/// The region as "X,Y WxH": the box given, else slurp's, trimmed to an even
/// size in device pixels (see [`even`]).
fn region(geometry: Option<&str>) -> Option<String> {
    let g = match geometry.filter(|g| valid_geometry(g)) {
        Some(g) => {
            let (size, pos) = g.split_once('+')?;
            let (x, y) = pos.split_once('+')?;
            format!("{x},{y} {size}")
        }
        None => {
            let out = Command::new("slurp").stderr(Stdio::null()).output().ok()?;
            let g = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            (out.status.success() && !g.is_empty()).then_some(g)?
        }
    };
    let monitors = monitors();
    Some(evened(&g, |x, y| monitor_at(&monitors, x, y).and_then(|m| m["scale"].as_f64()).unwrap_or(1.0)).unwrap_or(g))
}

fn parse_area(g: &str) -> Option<(f64, f64, f64, f64)> {
    let (pos, size) = g.split_once(' ')?;
    let (x, y) = pos.split_once(',')?;
    let (w, h) = size.split_once('x')?;
    Some((x.parse().ok()?, y.parse().ok()?, w.parse().ok()?, h.parse().ok()?))
}

/// "X,Y WxH" with W and H shrunk, by a few px at most, so the recording's
/// size in device pixels is even. H.264's 4:2:0 frames want even sizes; an
/// odd one (914 x 1.5 = 1371) made a recording that hung the GPU in mpv.
fn evened(g: &str, scale_at: impl Fn(f64, f64) -> f64) -> Option<String> {
    let (x, y, w, h) = parse_area(g)?;
    let s = scale_at(x, y);
    Some(format!("{x},{y} {}x{}", even(w, s), even(h, s)))
}

/// The largest length at most `len` (and at most 7 less) whose size at
/// `scale` is a whole, even number of pixels.
fn even(len: f64, scale: f64) -> f64 {
    let fits = |l: f64| {
        let px = l * scale;
        l >= 2.0 && (px - px.round()).abs() < 1e-6 && (px.round() as i64) % 2 == 0
    };
    (0..8).map(|d| len - f64::from(d)).find(|l| fits(*l)).unwrap_or(len)
}

/// A crop of a monitor's frame, in its device pixels: x, y, width, height.
type Crop = (u32, u32, u32, u32);

/// The output to capture, and the part of it to keep: the region's monitor
/// and the region in its pixels, or the focused monitor whole.
fn target(area: Option<&str>) -> Option<(String, Option<Crop>)> {
    let Some((x, y, w, h)) = area.and_then(parse_area) else { return Some((focused_output()?, None)) };
    let monitors = monitors();
    let m = monitor_at(&monitors, x, y)?;
    let name = m["name"].as_str()?.to_owned();
    let (mx, my, s) = (m["x"].as_f64().unwrap_or(0.0), m["y"].as_f64().unwrap_or(0.0), m["scale"].as_f64().unwrap_or(1.0));
    let (mw, mh) = (m["width"].as_u64().unwrap_or(0) as u32, m["height"].as_u64().unwrap_or(0) as u32);
    Some((name, Some(crop((x - mx, y - my, w, h), s, (mw, mh)))))
}

/// A logical box on a monitor as device pixels, kept inside the monitor and
/// even-sized.
fn crop((x, y, w, h): (f64, f64, f64, f64), scale: f64, (mw, mh): (u32, u32)) -> Crop {
    let px = |v: f64| (v * scale).round().max(0.0) as u32;
    let (cx, cy) = (px(x).min(mw.saturating_sub(2)), px(y).min(mh.saturating_sub(2)));
    let cw = px(w).min(mw - cx).max(2) & !1;
    let ch = px(h).min(mh - cy).max(2) & !1;
    (cx, cy, cw, ch)
}

fn next_path() -> PathBuf {
    let stamp = glib::DateTime::now_local().and_then(|d| d.format("%Y-%m-%d_%H.%M.%S")).map(|s| s.to_string()).unwrap_or_default();
    // Not with_extension: it takes the seconds (".04") for an extension.
    let base = recordings_dir().join(format!("recording_{stamp}"));
    let mut path = PathBuf::from(format!("{}.mp4", base.display()));
    let mut i = 1;
    while path.exists() {
        path = PathBuf::from(format!("{}-{i}.mp4", base.display()));
        i += 1;
    }
    path
}

fn pactl(what: &str) -> Option<String> {
    let out = Command::new("pactl").arg(what).stderr(Stdio::null()).output().ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !name.is_empty()).then_some(name)
}

fn log_path() -> PathBuf {
    glib::user_state_dir().join("eclipse-shell").join("recorder.log")
}

/// The capture process's output, and ffmpeg's, kept for when a recording
/// fails.
fn log_file() -> Option<std::fs::File> {
    let path = log_path();
    std::fs::create_dir_all(path.parent()?).ok()?;
    std::fs::File::create(path).ok()
}

/// Why a recording failed: the last line of the log.
fn failure_reason() -> String {
    let log = std::fs::read_to_string(log_path()).unwrap_or_default();
    let last = log.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("the recorder exited at once");
    last.trim_start_matches("eclipse-shell record: ").to_owned()
}

fn nonempty(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() > 0)
}

struct Start {
    region: bool,
    geometry: Option<String>,
    desktop_audio: bool,
    mic: bool,
}

fn start(opts: Start) -> glib::ExitCode {
    if running() {
        notify(&["Screen recording", "A recording is already running"]);
        return glib::ExitCode::SUCCESS;
    }
    // Installed on first use; ensure() says why if it can't be.
    if !crate::deps::ensure("ffmpeg", "ffmpeg") {
        eprintln!("eclipse-shell record: ffmpeg is not installed");
        return glib::ExitCode::FAILURE;
    }
    let mut args = vec!["record".to_owned(), "capture".to_owned()];
    if opts.region {
        let Some(g) = region(opts.geometry.as_deref()) else { return glib::ExitCode::SUCCESS };
        args.extend(["--area".to_owned(), g]);
    }
    if opts.desktop_audio {
        args.push("--desktop-audio".into());
    }
    if opts.mic {
        args.push("--mic".into());
    }
    let Ok(exe) = crate::exe() else { return glib::ExitCode::FAILURE };
    let err = log_file().map_or_else(Stdio::null, Stdio::from);
    use std::os::unix::process::CommandExt;
    let mut child = match Command::new(exe).args(&args).process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(err).spawn() {
        Ok(c) => c,
        Err(e) => {
            notify(&["-u", "critical", "Screen recording failed", &e.to_string()]);
            return glib::ExitCode::FAILURE;
        }
    };
    // Up once the first frame is in; gone at once when it can't start.
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        if running() {
            return glib::ExitCode::SUCCESS;
        }
        if matches!(child.try_wait(), Ok(Some(_))) {
            let reason = failure_reason();
            eprintln!("eclipse-shell record: {reason}");
            notify(&["-u", "critical", "Screen recording failed", &format!("{reason}\nDetails: {}", log_path().display())]);
            return glib::ExitCode::FAILURE;
        }
    }
    glib::ExitCode::SUCCESS
}

fn stop() -> glib::ExitCode {
    let Some(pid) = recording_pid() else {
        notify(&["Screen recording", "No active recording found"]);
        return glib::ExitCode::SUCCESS;
    };
    // SAFETY: a signal to the capture process, which finishes the file.
    unsafe { libc::kill(pid, libc::SIGINT) };
    glib::ExitCode::SUCCESS
}

/// The encoder a recording would use on this machine.
pub fn encoder_info() -> String {
    let Settings { codec, encoder, .. } = settings();
    match render_node().filter(|_| encoder == "gpu") {
        Some(node) => format!("VAAPI {} on {node}, else CPU {}", hw_codec(&codec), sw_codec(&codec)),
        None => format!("CPU {}", sw_codec(&codec)),
    }
}

// ---- the capture process -----------------------------------------------------

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

enum Encoder {
    Vaapi(String),
    Cpu,
}

/// Whether ffmpeg can encode `codec` through VAAPI on `node`: one tiny frame.
fn vaapi_works(node: &str, codec: &str) -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "quiet", "-nostdin", "-vaapi_device", node, "-f", "lavfi", "-i", "color=s=256x256:d=0.1", "-vf", "format=nv12,hwupload", "-c:v", hw_codec(codec), "-frames:v", "1", "-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// ffmpeg's arguments: raw frames on stdin, stamped with the time they come
/// in (frames arrive when the screen changes, and the output's constant rate
/// fills between them), and `audio` raw s16 streams on fds 3 and up.
fn ffmpeg_args(encoder: &Encoder, s: &Settings, pix_fmt: &str, (w, h): (u32, u32), audio: usize, file: &Path) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y"].map(String::from).to_vec();
    if let Encoder::Vaapi(node) = encoder {
        a.extend(["-vaapi_device".into(), node.clone()]);
    }
    a.extend(["-f", "rawvideo", "-pixel_format", pix_fmt, "-video_size", &format!("{w}x{h}"), "-use_wallclock_as_timestamps", "1", "-thread_queue_size", "8", "-i", "pipe:0"].map(String::from));
    for i in 0..audio {
        a.extend(["-f", "s16le", "-ar", "48000", "-ac", "2", "-thread_queue_size", "1024", "-i", &format!("pipe:{}", 3 + i)].map(String::from));
    }
    let vf = if matches!(encoder, Encoder::Vaapi(_)) { "format=nv12,hwupload" } else { "format=yuv420p" };
    let mut graph = format!("[0:v]{vf}[v]");
    if audio == 2 {
        graph.push_str(";[1:a][2:a]amix=inputs=2:duration=longest:normalize=0[a]");
    }
    a.extend(["-filter_complex".into(), graph, "-map".into(), "[v]".into()]);
    match audio {
        0 => {}
        1 => a.extend(["-map".into(), "1:a".into()]),
        _ => a.extend(["-map".into(), "[a]".into()]),
    }
    a.extend(["-fps_mode".into(), "cfr".into(), "-r".into(), s.fps.to_string()]);
    match encoder {
        Encoder::Vaapi(_) => a.extend(["-c:v".into(), hw_codec(&s.codec).into(), "-qp".into(), qp_for(&s.quality).to_string()]),
        Encoder::Cpu => {
            a.extend(["-c:v".into(), sw_codec(&s.codec).into(), "-crf".into(), crf_for(&s.quality, &s.codec).to_string()]);
            if s.codec == "av1" {
                a.extend(["-preset".into(), "10".into()]);
            } else {
                // zerolatency: no lookahead, so a 2880x1864 frame stream
                // needs 270 MB, not 1.2 GB.
                a.extend(["-preset", "veryfast", "-tune", "zerolatency"].map(String::from));
            }
        }
    }
    if audio > 0 {
        a.extend(["-c:a", "aac", "-b:a", "192k"].map(String::from));
    }
    a.extend(["-movflags".into(), "+faststart".into(), file.display().to_string()]);
    a
}

/// parec on `device`, raw 48 kHz stereo s16 on its stdout.
fn parec(device: &str) -> Option<Child> {
    // A short latency: by default parec holds about two seconds back.
    Command::new("parec").args([&format!("--device={device}"), "--format=s16le", "--rate=48000", "--channels=2", "--raw", "--latency-msec=20"]).stdin(Stdio::null()).stdout(Stdio::piped()).spawn().ok()
}

/// Spawns ffmpeg with `audio` as its fds 3 and up.
fn spawn_ffmpeg(args: &[String], audio: &[std::os::fd::RawFd]) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    let mut fds = [-1; 2];
    fds[..audio.len()].copy_from_slice(audio);
    let n = audio.len();
    let mut cmd = Command::new("ffmpeg");
    cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::null());
    // SAFETY: only fcntl and dup2 between fork and exec. Each fd is first
    // copied above 10, so placing one on 3 or 4 can't clobber another.
    unsafe {
        cmd.pre_exec(move || {
            let mut high = [-1; 2];
            for i in 0..n {
                high[i] = libc::fcntl(fds[i], libc::F_DUPFD, 10);
                if high[i] < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            for i in 0..n {
                if libc::dup2(high[i], 3 + i as i32) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    cmd.spawn()
}

/// Writes the kept part of a frame: every row whole, or the crop's slice of
/// each row.
fn write_frame(out: &mut impl Write, pixels: &[u8], width: u32, crop: Option<Crop>) -> std::io::Result<()> {
    let Some((x, y, w, h)) = crop else { return out.write_all(pixels) };
    let stride = width as usize * 4;
    for row in y..y + h {
        let start = row as usize * stride + x as usize * 4;
        out.write_all(&pixels[start..start + w as usize * 4])?;
    }
    Ok(())
}

/// `eclipse-shell record capture [--area "X,Y WxH"] [--desktop-audio] [--mic]`:
/// the recording, until SIGINT.
fn capture(args: &[String]) -> glib::ExitCode {
    let area = args.iter().position(|a| a == "--area").and_then(|i| args.get(i + 1));
    let (desktop, mic) = (args.iter().any(|a| a == "--desktop-audio"), args.iter().any(|a| a == "--mic"));
    let fail = |reason: &str| {
        eprintln!("eclipse-shell record: {reason}");
        glib::ExitCode::FAILURE
    };
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic.
        unsafe { libc::signal(sig, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }

    let Some((output, crop)) = target(area.map(String::as_str)) else { return fail("no monitor to record") };
    let mut grab = match super::grab::Grab::open(&output) {
        Ok(g) => g,
        Err(e) => return fail(&format!("can't capture the screen: {e}")),
    };
    let crop = crop.filter(|&(x, y, w, h)| (x, y, w, h) != (0, 0, grab.width, grab.height));
    let size = crop.map_or((grab.width & !1, grab.height & !1), |(_, _, w, h)| (w, h));
    // An odd-sized monitor loses its last column or row.
    let crop = crop.or(((grab.width, grab.height) != size).then_some((0, 0, size.0, size.1)));

    let s = settings();
    let encoder = match render_node().filter(|_| s.encoder == "gpu") {
        Some(node) if vaapi_works(&node, &s.codec) => Encoder::Vaapi(node),
        _ => Encoder::Cpu,
    };
    let mut devices = Vec::new();
    if desktop && let Some(sink) = pactl("get-default-sink") {
        devices.push(format!("{sink}.monitor"));
    }
    if mic && let Some(source) = pactl("get-default-source") {
        devices.push(source);
    }
    let mut parecs: Vec<Child> = devices.iter().filter_map(|d| parec(d)).collect();
    let audio_out: Vec<_> = parecs.iter_mut().filter_map(|p| p.stdout.take()).collect();
    use std::os::fd::AsRawFd;
    let fds: Vec<_> = audio_out.iter().map(AsRawFd::as_raw_fd).collect();

    let _ = std::fs::create_dir_all(recordings_dir());
    let file = next_path();
    let ffmpeg_args = ffmpeg_args(&encoder, &s, grab.pix_fmt, size, fds.len(), &file);
    let mut ffmpeg = match spawn_ffmpeg(&ffmpeg_args, &fds) {
        Ok(f) => f,
        Err(e) => {
            parecs.iter_mut().for_each(|p| drop(p.kill()));
            return fail(&format!("can't start ffmpeg: {e}"));
        }
    };
    // ffmpeg holds the audio pipes now; parec's EOF must reach it alone.
    drop(audio_out);
    let mut out = std::io::BufWriter::with_capacity(1 << 20, ffmpeg.stdin.take().expect("piped stdin"));

    let width = grab.width;
    let tick = Duration::from_secs_f64(1.0 / f64::from(s.fps.max(1)));
    let spawned = Instant::now();
    // Up, for `record` and the island, once a frame is in and ffmpeg has
    // stayed up a moment: a bad setting makes it quit only after the first
    // frame fits in the pipe.
    let mut first_frame = false;
    let mut started = false;
    let mut error: Option<String> = None;
    while !STOP.load(Ordering::SeqCst) {
        if first_frame && !started && spawned.elapsed() > Duration::from_millis(300) {
            if !matches!(ffmpeg.try_wait(), Ok(None)) {
                error = Some("ffmpeg quit".into());
                break;
            }
            started = true;
            let _ = std::fs::create_dir_all(pid_path().parent().unwrap_or(Path::new("/")));
            let _ = std::fs::write(pid_path(), std::process::id().to_string());
        }
        let pixels = match grab.next(Duration::from_millis(100)) {
            Ok(Some(p)) => p,
            Ok(None) => continue,
            Err(e) => {
                error = Some(e);
                break;
            }
        };
        let at = Instant::now();
        if write_frame(&mut out, pixels, width, crop).and_then(|()| out.flush()).is_err() {
            error = Some("ffmpeg quit".into());
            break;
        }
        first_frame = true;
        // No more than the frame rate asks for.
        if let Some(rest) = tick.checked_sub(at.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    // The last frame again, so a still screen at the end lasts until now.
    if error.is_none() && started {
        let _ = write_frame(&mut out, grab.last(), grab.width, crop).and_then(|()| out.flush());
    }
    // SIGINT, not kill(): parec hands over what it holds, then exits.
    for p in &mut parecs {
        // SAFETY: a signal to our own child.
        unsafe { libc::kill(p.id() as i32, libc::SIGINT) };
        let _ = p.wait();
    }
    drop(out);
    let encoded = ffmpeg.wait().is_ok_and(|s| s.success());
    if std::fs::read_to_string(pid_path()).is_ok_and(|p| p.trim() == std::process::id().to_string()) {
        let _ = std::fs::remove_file(pid_path());
    }

    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match (error, encoded && nonempty(&file)) {
        (None, true) => {
            notify(&["Screen recording saved", &format!("Videos/Recordings/{name}")]);
            glib::ExitCode::SUCCESS
        }
        (error, saved) => {
            let reason = error.unwrap_or_else(|| "ffmpeg couldn't finish the file".into());
            let reason = if reason == "ffmpeg quit" { format!("ffmpeg quit: {}", failure_reason()) } else { reason };
            // Before the first frame, `record` is still waiting and says so.
            if started {
                let what = if saved { format!("{reason}\nWhat was recorded is in Videos/Recordings/{name}") } else { format!("{reason}\nDetails: {}", log_path().display()) };
                notify(&["-u", "critical", "Screen recording stopped", &what]);
            }
            if !saved {
                let _ = std::fs::remove_file(&file);
            }
            fail(&reason)
        }
    }
}

pub fn main(args: &[String]) -> glib::ExitCode {
    match args.first().map(String::as_str) {
        Some("stop") => return stop(),
        Some("capture") => return capture(&args[1..]),
        Some("status") => {
            println!("{}", if running() { "recording" } else { "idle" });
            return glib::ExitCode::SUCCESS;
        }
        Some("info") => {
            println!("{}", serde_json::json!({ "backend": "ffmpeg", "encoder": encoder_info() }));
            return glib::ExitCode::SUCCESS;
        }
        _ => {}
    }
    let mut opts = Start { region: false, geometry: None, desktop_audio: false, mic: false };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--region" => {
                opts.region = true;
                if args.get(i + 1).is_some_and(|g| valid_geometry(g)) {
                    i += 1;
                    opts.geometry = Some(args[i].clone());
                }
            }
            "--desktop-audio" => opts.desktop_audio = true,
            "--mic" => opts.mic = true,
            other => {
                eprintln!("eclipse-shell record: unknown argument: {other}");
                eprintln!("usage: eclipse-shell record [--region [WxH+X+Y]] [--desktop-audio] [--mic] | stop | status | info");
                return glib::ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    start(opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_and_presets() {
        // The region that hung the GPU: 914x439 at 1.5 was 1371x658.5.
        assert_eq!(evened("171,323 914x439", |_, _| 1.5).as_deref(), Some("171,323 912x436"));
        assert_eq!(evened("10,20 800x600", |_, _| 1.0).as_deref(), Some("10,20 800x600"));
        assert_eq!(evened("0,0 801x601", |_, _| 2.0).as_deref(), Some("0,0 801x601"));
        assert_eq!(evened("0,0 801x601", |_, _| 1.0).as_deref(), Some("0,0 800x600"));
        assert_eq!(qp_for("ultra"), 16);
        assert_eq!(crf_for("high", "av1"), 33);
        assert_eq!(hw_codec("hevc"), "hevc_vaapi");
        assert_eq!(sw_codec("x"), "libx264");
        assert!(!valid_geometry("800x600"));
    }

    #[test]
    fn crops() {
        // A box at 1.6 on a 2880x1864 panel.
        assert_eq!(crop((100.0, 50.0, 400.0, 300.0), 1.6, (2880, 1864)), (160, 80, 640, 480));
        // Hanging off the edge: kept inside, even.
        assert_eq!(crop((1700.0, 1100.0, 400.0, 300.0), 1.6, (2880, 1864)), (2720, 1760, 160, 104));
    }

    #[test]
    fn crop_rows() {
        // 4x2 frame, pixel n = [n; 4]; keep the 2x1 box at (1, 1).
        let pixels: Vec<u8> = (0..8u8).flat_map(|n| [n; 4]).collect();
        let mut out = Vec::new();
        write_frame(&mut out, &pixels, 4, Some((1, 1, 2, 1))).unwrap();
        assert_eq!(out, [[5u8; 4], [6; 4]].concat());
    }
}
