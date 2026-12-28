//! Running other programs: their output without blocking the main thread, and
//! where the shell's root helper is.

use std::ffi::OsStr;

use gtk::gio;
use gtk4 as gtk;

/// What everything that needs root goes through (src/bin/eclipse-shell-priv/).
pub const HELPER: &str = "/usr/local/libexec/eclipse-shell-priv";

/// What `argv` prints, once it's done; None if it couldn't run. Bytes that
/// aren't UTF-8 (cliphist lists some entries raw) become U+FFFD, so one of
/// them doesn't lose the rest.
pub async fn output(argv: &[&str]) -> Option<String> {
    let argv: Vec<&OsStr> = argv.iter().map(OsStr::new).collect();
    let process = gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE).ok()?;
    let (stdout, _) = process.communicate_future(None).await.ok()?;
    stdout.map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}
