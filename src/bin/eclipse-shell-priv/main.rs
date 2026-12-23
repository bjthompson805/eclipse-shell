//! eclipse-shell-priv: the few root actions eclipse-shell needs. Installed at
//! /usr/local/libexec/eclipse-shell-priv, owned by root, with a sudo (or doas)
//! rule letting the desktop user run it, and nothing else, without a
//! password. Every argument is checked against a fixed list before it reaches
//! a command, and commands run with a fixed PATH and nothing else from the
//! caller's environment. What it keeps is in /var/db/eclipse-shell/.
//!
//! It's built from this repo but kept apart from the shell, with std and libc
//! alone, so what runs as root stays small.
//!
//! SPDX-License-Identifier: BSD-2-Clause

mod bt;
#[allow(dead_code)]
#[path = "../../n1wifi.rs"]
mod n1wifi;
mod power;
mod wifi;

use std::ffi::OsString;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

const USAGE: &str = "\
usage: eclipse-shell-priv <command>

  power-profile saver|balanced|performance
      Set powerd's modes on AC and battery (kept in rc.conf) and the AMD
      CPPC energy preference to match.
  power-profile apply
      Set the energy preference again for the profile in rc.conf (boot).
  charge-limit on|off
  charge-limit set <5-100>
  charge-limit full-when-off on|off
      The battery charge limit, through the Apple SMC or ASUS firmware.
      Settings live in /var/db/eclipse-shell/charge-limit, readable by
      everyone.
  charge-limit probe|apply|release
      Check for support; write the limit (boot); lift it to 100% before
      power-off if full-when-off is on (shutdown).
  wifi on|off
      Bring every Wi-Fi interface up or down; on an M5 Mac, the N1 radio
      (on again rejoins the boot network).
  n1wifi join <ssid-hex> known|new|open
      Join through /dev/n1wifi: known uses the stored key, new reads a PMK
      (64 hex digits) on stdin and stores it once the join works, open joins
      an open network and remembers it. Then DHCP.
  n1wifi disconnect
  n1wifi boot <ssid-hex>
      Make a known network the one the kernel joins at boot (loader.conf).
  bt pair <addr> [name]
      Remember a device: name it in /etc/bluetooth/hosts and give hcsecd a
      PIN for it, so the first connection pairs.
  bt forget <addr>
      Undo pair, audio and input for a device.
  bt audio on|off <addr>
      A virtual_oss profile playing to a headset or speaker.
  bt input on|off <addr>
      A keyboard or mouse through bthidd.
  bt power on|off
      Detach or attach the adapter's driver.
  pkg-install ffmpeg|wl-clipboard|cliphist|grim|slurp
      Install a tool the shell runs, the first time it's needed. Only
      these: it never upgrades or installs anything else.
";

/// Where the helper keeps what it must remember, root's and readable by
/// everyone (the shell shows it): the charge limit, the N1's known networks.
pub const STATE_DIR: &str = "/var/db/eclipse-shell";

pub const PATH: &str ="/sbin:/bin:/usr/sbin:/usr/bin:/usr/local/sbin:/usr/local/bin";

/// Why a command didn't finish. The shell shows the last line of stderr, and
/// takes exit status 2 to mean the helper is missing or too old for it.
pub enum Fail {
    /// The arguments aren't a command: usage, exit 2.
    Usage,
    /// A message for stderr, and the exit status.
    Msg(String, u8),
    /// A command failed and said why itself; its exit status.
    Status(u8),
}

pub type R<T = ()> = Result<T, Fail>;

pub fn fail<T>(why: impl Into<String>) -> R<T> {
    Err(Fail::Msg(why.into(), 1))
}

fn main() -> ExitCode {
    // SAFETY: plain libc calls with no pointers.
    let root = unsafe {
        libc::umask(0o022);
        libc::geteuid() == 0
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = if root { dispatch(&args) } else { fail("eclipse-shell-priv: run it as root, through sudo or doas") };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Fail::Usage) => {
            eprint!("{USAGE}");
            ExitCode::from(2)
        }
        Err(Fail::Msg(why, status)) => {
            eprintln!("{why}");
            ExitCode::from(status)
        }
        Err(Fail::Status(status)) => ExitCode::from(status),
    }
}

fn dispatch(args: &[&str]) -> R {
    match args {
        ["power-profile", profile] => power::profile(profile),
        ["charge-limit", rest @ ..] => power::charge_limit(rest),
        ["wifi", state] => wifi::radio(state),
        ["n1wifi", rest @ ..] => wifi::n1(rest),
        ["bt", rest @ ..] => bt::bt(rest),
        ["pkg-install", package @ ("ffmpeg" | "wl-clipboard" | "cliphist" | "grim" | "slurp")] => run(&mut cmd("pkg", &["install", "-y", package])),
        _ => Err(Fail::Usage),
    }
}

// ---- commands ----------------------------------------------------------------

/// A command with a fixed PATH and nothing else from the caller's environment.
pub fn cmd(program: &str, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    command.args(args).env_clear().env("PATH", PATH);
    command
}

/// Runs a command, its output going where this program's does. A failure
/// ends the action with the command's exit status; the command says why.
pub fn run(command: &mut Command) -> R {
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(Fail::Status(status.code().map_or(1, |c| u8::try_from(c).unwrap_or(1)))),
        Err(e) => fail(format!("{}: {e}", command.get_program().to_string_lossy())),
    }
}

/// [`run`] with stdout discarded.
pub fn run_quiet(command: &mut Command) -> R {
    run(command.stdout(Stdio::null()))
}

/// Runs a command for its effect alone, output discarded and a failure
/// ignored; whether it worked.
pub fn try_run(command: &mut Command) -> bool {
    command.stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// A command's stdout without its trailing newlines, whether or not it
/// succeeded (empty if it couldn't run); stderr discarded.
pub fn output(command: &mut Command) -> String {
    command.stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).trim_end_matches('\n').to_owned()).unwrap_or_default()
}

/// Restarts a service, or starts it if it isn't running.
pub fn restart(service: &str) -> R {
    if try_run(&mut cmd("service", &[service, "restart"])) {
        return Ok(());
    }
    run_quiet(&mut cmd("service", &[service, "start"]))
}

/// Restarts a service if it's running.
pub fn restart_if_running(service: &str) -> R {
    if try_run(&mut cmd("service", &[service, "status"])) {
        run_quiet(&mut cmd("service", &[service, "restart"]))?;
    }
    Ok(())
}

// ---- files -------------------------------------------------------------------

fn io_fail(path: &Path) -> impl FnOnce(io::Error) -> Fail + '_ {
    move |e| Fail::Msg(format!("{}: {e}", path.display()), 1)
}

/// A file's contents, or None if there's no such file.
pub fn read_if_file(path: &Path) -> R<Option<Vec<u8>>> {
    if !path.is_file() {
        return Ok(None);
    }
    fs::read(path).map(Some).map_err(io_fail(path))
}

/// A file's permission bits.
pub fn mode_of(path: &Path) -> R<u32> {
    fs::metadata(path).map(|m| m.permissions().mode() & 0o777).map_err(io_fail(path))
}

pub fn set_mode(path: &Path, mode: u32) -> R {
    fs::set_permissions(path, Permissions::from_mode(mode)).map_err(io_fail(path))
}

/// Replaces `path` with `text` in one step, through `path.new`, which is
/// created afresh with `mode`, so it's never readable by more than that.
pub fn replace(path: &Path, text: &[u8], mode: u32) -> R {
    let mut new = OsString::from(path.as_os_str());
    new.push(".new");
    let new = Path::new(&new);
    let _ = fs::remove_file(new);
    let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(new).map_err(io_fail(new))?;
    file.write_all(text).map_err(io_fail(new))?;
    drop(file);
    set_mode(new, mode)?;
    fs::rename(new, path).map_err(io_fail(path))
}

/// Adds `text` to the end of `path`, creating it with `mode` if it's missing.
pub fn append(path: &Path, text: &[u8], mode: u32) -> R {
    let mut file = OpenOptions::new().append(true).create(true).mode(mode).open(path).map_err(io_fail(path))?;
    file.write_all(text).map_err(io_fail(path))
}

/// A directory of root's, made if missing, readable by everyone.
pub fn root_dir(path: &Path) -> R {
    fs::create_dir_all(path).map_err(io_fail(path))?;
    std::os::unix::fs::chown(path, Some(0), Some(0)).map_err(io_fail(path))?;
    set_mode(path, 0o755)
}

/// A file's lines as grep and awk see them: none for a final newline.
pub fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let body = text.strip_suffix(b"\n").unwrap_or(text);
    (!text.is_empty()).then(|| body.split(|&b| b == b'\n')).into_iter().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_like_grep() {
        assert_eq!(lines(b"").count(), 0);
        assert_eq!(lines(b"a\nb\n").collect::<Vec<_>>(), [b"a", b"b"]);
        assert_eq!(lines(b"a\nb").collect::<Vec<_>>(), [b"a", b"b"]);
        assert_eq!(lines(b"\n").collect::<Vec<_>>(), [b""]);
    }
}
