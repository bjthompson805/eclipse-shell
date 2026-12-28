//! Clipboard history, kept by cliphist. The shell starts the wl-paste
//! watchers that record each copy (text and images) unless they're running
//! already, and reads, copies back, deletes and wipes through cliphist. A copy
//! whose program has gone is put back on the clipboard.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use gtk4 as gtk;

use crate::command::output;

#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    /// cliphist's id, newest highest.
    pub id: String,
    /// The text, or for an image cliphist's description of it.
    pub preview: String,
    pub image: Option<ImageInfo>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImageInfo {
    /// e.g. "82 KiB".
    pub size: String,
    /// e.g. "png".
    pub format: String,
    /// e.g. "810×888".
    pub dimensions: String,
}

thread_local! {
    /// Image entries' thumbnails, by id.
    static THUMBS: RefCell<HashMap<String, gdk::Texture>> = RefCell::default();
}

/// Starts recording copies, unless something already is; installs
/// wl-clipboard and cliphist first if they're missing.
pub fn start() {
    glib::spawn_future_local(async {
        let tools = gio::spawn_blocking(|| crate::deps::ensure("wl-paste", "wl-clipboard") && crate::deps::ensure("cliphist", "cliphist")).await;
        if !tools.unwrap_or(false) {
            return;
        }
        for kind in ["text", "image"] {
            let pattern = format!("wl-paste --type {kind} --watch cliphist");
            if output(&["pgrep", "-f", &pattern]).await.is_some_and(|o| !o.trim().is_empty()) {
                continue;
            }
            let argv = ["wl-paste", "--type", kind, "--watch", "cliphist", "store"].map(std::ffi::OsStr::new);
            if let Err(e) = gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_SILENCE | gio::SubprocessFlags::STDERR_SILENCE) {
                eprintln!("eclipse-shell: clipboard history isn't recording: {e}");
            }
        }
        keep().await;
    });
}

/// How long to let cliphist record a copy, or another program copy, before
/// looking.
const SETTLE: Duration = Duration::from_millis(400);

/// Prints the clipboard's state at each change. wl-paste outlives the shell,
/// so once nobody reads this it ends itself.
const WATCH: &str = r#"trap "" PIPE; echo "$CLIPBOARD_STATE" 2>/dev/null || kill "$PPID""#;

/// What of the clipboard's contents the history has.
#[derive(Default)]
struct Kept {
    /// The newest entry there was when last looked at.
    newest: u64,
    /// The entry that is on the clipboard now, if it was recorded.
    current: Option<u64>,
}

impl Kept {
    /// A copy has settled, with `newest` the history's newest entry since. A
    /// copy that cliphist didn't record leaves the newest one as it was.
    fn settle(&mut self, newest: Option<u64>) {
        if let Some(id) = newest.filter(|id| *id > self.newest) {
            self.newest = id;
            self.current = Some(id);
        }
    }
}

/// Puts the last copy back when the clipboard empties: on Wayland what's
/// copied goes away with the program it was copied from. Only what the
/// history has comes back, so nothing marked as sensitive does, nor an entry
/// that has been deleted.
async fn keep() {
    let argv = ["wl-paste", "--watch", "sh", "-c", WATCH].map(std::ffi::OsStr::new);
    let watcher = match gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE) {
        Ok(watcher) => watcher,
        Err(e) => return eprintln!("eclipse-shell: the clipboard won't outlive the programs copied from: {e}"),
    };
    let Some(stdout) = watcher.stdout_pipe() else { return };
    let lines = gio::DataInputStream::new(&stdout);
    let kept = Rc::new(RefCell::new(Kept::default()));
    // Bumped by every change, so what an earlier one started stops.
    let change = Rc::new(Cell::new(0_u64));
    let mut copied = false;
    while let Ok(Some(state)) = lines.read_line_utf8_future(glib::Priority::DEFAULT).await {
        change.set(change.get() + 1);
        let emptied = state == "nil" || state == "clear";
        if !emptied {
            kept.borrow_mut().current = None;
            copied = state == "data";
        }
        if !copied {
            continue;
        }
        let (kept, change, this) = (kept.clone(), change.clone(), change.get());
        glib::spawn_future_local(async move {
            glib::timeout_future(SETTLE).await;
            let clips = list().await;
            if change.get() != this {
                return;
            }
            kept.borrow_mut().settle(clips.first().and_then(|c| c.id.parse().ok()));
            let current = kept.borrow().current;
            let Some(clip) = clips.iter().find(|c| emptied && current.is_some_and(|id| c.id == id.to_string())) else { return };
            let mime = clip.image.as_ref().map_or("text/plain;charset=utf-8".to_owned(), |i| format!("image/{}", i.format));
            let Some(bytes) = decode(&clip.id).await else { return };
            if change.get() == this {
                let _ = gio::spawn_blocking(move || put(&bytes, &mime)).await;
            }
        });
    }
}

/// The history, newest first.
pub async fn list() -> Vec<Clip> {
    output(&["cliphist", "list"]).await.map(|text| parse(&text)).unwrap_or_default()
}

fn parse(text: &str) -> Vec<Clip> {
    text.lines()
        .filter_map(|line| {
            let (id, preview) = line.split_once('\t')?;
            Some(Clip { id: id.to_owned(), preview: preview.to_owned(), image: image_info(preview) })
        })
        .collect()
}

/// "[[ binary data 82 KiB png 810x888 ]]" describes an image.
fn image_info(preview: &str) -> Option<ImageInfo> {
    let inner = preview.strip_prefix("[[ binary data ")?.strip_suffix(" ]]")?;
    let words: Vec<&str> = inner.split_whitespace().collect();
    let [number, unit, format, rest @ ..] = words.as_slice() else { return None };
    Some(ImageInfo { size: format!("{number} {unit}"), format: (*format).to_owned(), dimensions: rest.first().map(|d| d.replace('x', "\u{d7}")).unwrap_or_default() })
}

/// Puts `bytes` on the clipboard through wl-copy, in a process group of its
/// own so nothing that ends here takes it down: wl-copy forks a server that
/// must live until a paste, outliving the app that copied.
pub fn put(bytes: &[u8], mime: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut child = Command::new("wl-copy").args(["--type", mime]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(bytes)?;
    }
    // The foreground wl-copy exits once its server has the data.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Puts an entry back on the clipboard.
pub fn copy(id: &str) {
    run_with_id("cliphist decode | wl-copy", id);
}

pub fn delete(id: &str) {
    run_with_id("cliphist delete", id);
    THUMBS.with(|t| t.borrow_mut().remove(id));
}

pub async fn wipe() {
    let _ = output(&["cliphist", "wipe"]).await;
    THUMBS.with(|t| t.borrow_mut().clear());
}

/// An image entry's picture, if it's been decoded.
pub fn cached_thumbnail(id: &str) -> Option<gdk::Texture> {
    THUMBS.with(|t| t.borrow().get(id).cloned())
}

/// An image entry's picture, decoded once and kept.
pub async fn thumbnail(id: &str) -> Option<gdk::Texture> {
    if let Some(known) = THUMBS.with(|t| t.borrow().get(id).cloned()) {
        return Some(known);
    }
    let texture = gdk::Texture::from_bytes(&decode(id).await?).ok()?;
    THUMBS.with(|t| t.borrow_mut().insert(id.to_owned(), texture.clone()));
    Some(texture)
}

/// An entry's contents.
async fn decode(id: &str) -> Option<glib::Bytes> {
    let process = gio::Subprocess::newv(
        &["sh", "-c", "printf '%s' \"$1\" | cliphist decode", "sh", id].map(std::ffi::OsStr::new),
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
    )
    .ok()?;
    let (bytes, _) = process.communicate_future(None).await.ok()?;
    bytes.filter(|b| !b.is_empty())
}

/// Runs `script` with the entry's id on its standard input, as cliphist
/// takes it, without waiting.
fn run_with_id(script: &str, id: &str) {
    let script = format!("printf '%s' \"$1\" | {script}");
    let argv = ["sh", "-c", &script, "sh", id].map(std::ffi::OsStr::new);
    if let Ok(p) = gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_SILENCE | gio::SubprocessFlags::STDERR_SILENCE) {
        p.wait_async(gio::Cancellable::NONE, |_| {});
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_what_was_recorded() {
        let mut kept = Kept::default();
        kept.settle(Some(7));
        assert_eq!(kept.current, Some(7));
        // A copy the history left out: the newest entry isn't it.
        kept.current = None;
        kept.settle(Some(7));
        assert_eq!(kept.current, None);
        // Nor is the one that's newest after a delete.
        kept.settle(Some(5));
        assert_eq!(kept.current, None);
        kept.settle(Some(8));
        assert_eq!(kept.current, Some(8));
        kept.settle(None);
        assert_eq!(kept.current, Some(8));
    }

    #[test]
    fn reads_text_and_images() {
        let clips = parse("2188\t[[ binary data 82 KiB png 810x888 ]]\n2187\tsudo make install\n");
        assert_eq!(clips.len(), 2);
        let image = clips[0].image.as_ref().expect("an image");
        assert_eq!((image.size.as_str(), image.format.as_str(), image.dimensions.as_str()), ("82 KiB", "png", "810\u{d7}888"));
        assert_eq!(clips[1].preview, "sudo make install");
        assert!(clips[1].image.is_none());
    }
}
