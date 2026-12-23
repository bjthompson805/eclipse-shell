//! The Wi-Fi radio, and the N1 on M5 Macs. The N1's firmware does 802.11
//! and WPA2 itself: the host sees an Ethernet interface, n1w0, and joins
//! through ioctls on /dev/n1wifi (no wlan, no wpa_supplicant).
//!
//! A known network's key is its PMK in /var/db/eclipse-shell/wifi/<ssid hex>,
//! readable by root alone (the names are just SSIDs, so the shell may list
//! them); an open network's file says "open". The network the kernel joins
//! at boot is the loader's hw.apple_n1.ssid and hw.apple_n1.pmk (none for an
//! open one); the kernel drops the PMK from kenv
//! once read, so loader.conf is where it's looked up. Keys come in on stdin,
//! never argv, where ps would show them.

use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::n1wifi::{self, Device};
use crate::{Fail, PATH, R, STATE_DIR, cmd, fail, lines, mode_of, output, read_if_file, replace, root_dir, run, try_run};

const N1_KEYS: &str = "/var/db/eclipse-shell/wifi";
const LOADER_CONF: &str = "/boot/loader.conf";
const LOADER_BACKUP: &str = "/boot/loader.conf.pre-eclipse-shell";
const BOOT_SSID: &str = "hw.apple_n1.ssid";
const BOOT_PMK: &str = "hw.apple_n1.pmk";
/// What a known open network's key file holds in place of a PMK.
const OPEN: &str = "open";

/// The driver scans first when the SSID isn't listed (up to ~10 s) and then
/// waits 15 s for the firmware.
const JOIN_WAIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(100);
/// How long a join waits for a scan (or another join) under way to finish.
const BUSY_WAIT: Duration = Duration::from_secs(25);
/// A join holds if the link is still up this long after it.
const SETTLE: Duration = Duration::from_secs(3);
/// Joins tried when the access point drops each one straight away.
const JOIN_TRIES: u32 = 3;

fn n1_present() -> bool {
    fs::metadata(n1wifi::DEVICE).is_ok_and(|m| m.file_type().is_char_device())
}

fn device() -> R<Device> {
    Device::open().map_err(|e| Fail::Msg(format!("{}: {e}", n1wifi::DEVICE), 1))
}

fn busy(what: &str, e: &io::Error) -> Fail {
    Fail::Msg(
        match e.raw_os_error() {
            Some(libc::EBUSY) => "Wi-Fi is busy joining a network; try again".into(),
            _ => format!("{what}: {e}"),
        },
        1,
    )
}

pub fn radio(state: &str) -> R {
    let up = match state {
        "on" => "up",
        "off" => "down",
        _ => return Err(Fail::Usage),
    };
    for interface in output(&mut cmd("ifconfig", &["-g", "wlan"])).split_whitespace() {
        run(&mut cmd("ifconfig", &[interface, up]))?;
    }
    if n1_present() {
        device()?.radio(state == "on").map_err(|e| busy("radio", &e))?;
        if state == "on" {
            // The boot network, as the kernel would. Off on its own, so the
            // caller has its answer now.
            if let Ok(me) = std::env::current_exe() {
                let _ = std::process::Command::new(me)
                    .args(["n1wifi", "autojoin"])
                    .env_clear()
                    .env("PATH", PATH)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .spawn();
            }
        }
    }
    Ok(())
}

pub fn n1(args: &[&str]) -> R {
    if !n1_present() {
        return fail(format!("no N1 Wi-Fi device ({})", n1wifi::DEVICE));
    }
    match args {
        ["join", ssid, how @ ("known" | "new" | "open")] => {
            let ssid = ssid_arg(ssid)?;
            let mut text = match *how {
                "known" => stored(&ssid).ok_or_else(|| Fail::Msg("No key is stored for this network".into(), 1))?,
                "open" => OPEN.to_owned(),
                _ => {
                    let mut input = Vec::new();
                    io::stdin().take(128).read_to_end(&mut input).map_err(|e| Fail::Msg(format!("stdin: {e}"), 1))?;
                    let line = String::from_utf8_lossy(lines(&input).next().unwrap_or_default()).into_owned();
                    input.fill(0);
                    line
                }
            };
            let result = key(&text).and_then(|mut pmk| {
                let joined = join(&ssid, &pmk);
                pmk.fill(0);
                joined?;
                if *how == "known" { Ok(()) } else { remember(&ssid, &text) }
            });
            // SAFETY: zeros are valid UTF-8.
            unsafe { text.as_bytes_mut().fill(0) };
            result
        }
        ["disconnect"] => device()?.disconnect().map_err(|e| busy("disconnect", &e)),
        ["boot", ssid] => boot(ssid),
        ["autojoin"] => {
            autojoin();
            Ok(())
        }
        _ => Err(Fail::Usage),
    }
}

/// An SSID argument: 1 to 32 bytes in lower-case hex.
fn ssid_arg(hex: &str) -> R<Vec<u8>> {
    if hex.is_empty() || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(Fail::Msg(format!("not lower-case hex: {hex}"), 2));
    }
    n1wifi::unhex(hex, 1, 32).ok_or_else(|| Fail::Msg("bad hex length".into(), 2))
}

/// A PMK: exactly 32 bytes of lower-case hex (never echoed).
fn pmk_arg(hex: &str) -> R<Vec<u8>> {
    n1wifi::unhex(hex, 32, 32).ok_or_else(|| Fail::Msg("the key must be 64 lower-case hex digits".into(), 2))
}

/// A stored key or PMK as the kernel takes it: an open network's is
/// zeros, which the kernel ignores.
fn key(text: &str) -> R<Vec<u8>> {
    if text == OPEN { Ok(vec![0; 32]) } else { pmk_arg(text) }
}

/// The last setting of a loader.conf variable, quotes dropped. Read as the
/// shell reads it (src/wifi.rs).
fn loader_value(conf: &str, name: &str) -> Option<String> {
    conf.lines()
        .filter_map(|l| {
            let (key, value) = l.trim().split_once('=')?;
            (key.trim() == name).then(|| value.trim().trim_matches('"').to_owned())
        })
        .next_back()
}

fn loader_conf() -> String {
    fs::read(LOADER_CONF).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

/// The network's PMK in hex, from the stored keys or, for the boot network,
/// loader.conf.
fn stored(ssid: &[u8]) -> Option<String> {
    let path = Path::new(N1_KEYS).join(n1wifi::hex(ssid));
    let pmk = if path.is_file() {
        fs::read_to_string(&path).ok()?.lines().next()?.to_owned()
    } else {
        let conf = loader_conf();
        if loader_value(&conf, BOOT_SSID).is_some_and(|s| !s.is_empty() && s.as_bytes() == ssid) { loader_value(&conf, BOOT_PMK)? } else { return None }
    };
    (!pmk.is_empty()).then_some(pmk)
}

/// Keeps a network's key once a join with it worked.
fn remember(ssid: &[u8], pmk_hex: &str) -> R {
    root_dir(Path::new(STATE_DIR))?;
    root_dir(Path::new(N1_KEYS))?;
    replace(&Path::new(N1_KEYS).join(n1wifi::hex(ssid)), format!("{pmk_hex}\n").as_bytes(), 0o600)
}

/// Joins and waits for the outcome, then DHCP. An access point that drops
/// the link straight after the handshake (a phone's hotspot just turned on
/// does) is joined again, a couple of times.
fn join(ssid: &[u8], pmk: &[u8]) -> R {
    let device = device()?;
    let mut tries = 0;
    loop {
        tries += 1;
        join_once(&device, ssid, pmk)?;
        if holds(&device) {
            break;
        }
        if tries == JOIN_TRIES {
            return fail("The network dropped the connection; try again");
        }
    }
    dhcp();
    Ok(())
}

/// Whether the link stays up for a moment after a join.
fn holds(device: &Device) -> bool {
    let deadline = Instant::now() + SETTLE;
    while Instant::now() < deadline {
        sleep(POLL);
        if !device.status().is_ok_and(|s| s.flags & n1wifi::F_CONNECTED != 0) {
            return false;
        }
    }
    true
}

/// One join, waiting first for a scan or join already under way (the
/// shell's popout scans as it opens, and the shell rejoins on its own).
fn join_once(device: &Device, ssid: &[u8], pmk: &[u8]) -> R {
    let mut request = n1wifi::Join { ssid_len: ssid.len() as u8, ..n1wifi::Join::default() };
    let busy_until = Instant::now() + BUSY_WAIT;
    let (before, started) = loop {
        request.ssid[..ssid.len()].copy_from_slice(ssid);
        request.pmk.copy_from_slice(pmk);
        let before = device.status().map_err(|e| Fail::Msg(e.to_string(), 1))?.join_gen;
        let started = device.join(&mut request);
        request.pmk.fill(0);
        match started {
            Err(e) if e.raw_os_error() == Some(libc::EBUSY) && Instant::now() < busy_until => sleep(POLL * 5),
            started => break (before, started),
        }
    };
    started.map_err(|e| match e.raw_os_error() {
        Some(libc::EBUSY) => Fail::Msg("Wi-Fi is busy scanning or joining; try again".into(), 1),
        Some(libc::ENETDOWN) => Fail::Msg("Wi-Fi is off".into(), 1),
        _ => Fail::Msg(format!("join: {e}"), 1),
    })?;

    let deadline = Instant::now() + JOIN_WAIT;
    loop {
        let state = device.status().map_err(|e| Fail::Msg(e.to_string(), 1))?;
        if state.join_gen != before && state.flags & n1wifi::F_JOINING == 0 {
            match state.join_error {
                0 => break,
                libc::ENOENT => return fail("The network isn't in range"),
                libc::EOPNOTSUPP => return fail("This network's security isn't supported"),
                libc::ETIMEDOUT => return fail("Timed out joining; check the password"),
                libc::EIO => return fail(format!("The network turned the connection down (status {}); check the password", state.join_status)),
                e => return fail(format!("Joining failed: {}", io::Error::from_raw_os_error(e))),
            }
        }
        if Instant::now() >= deadline {
            return fail("Timed out joining the network");
        }
        sleep(POLL);
    }
    Ok(())
}

/// n1w0 reports no media type, so devd's stock dhclient rule never fires for
/// it; restart dhclient on the new link (a running one would hold on to the
/// old network's lease).
fn dhcp() {
    let pid = format!("/var/run/dhclient/dhclient.{}.pid", n1wifi::IFACE);
    if Path::new(&pid).is_file() && try_run(&mut cmd("pkill", &["-F", &pid])) {
        sleep(Duration::from_millis(500));
    }
    try_run(&mut cmd("dhclient", &["-b", n1wifi::IFACE]));
}

/// After the radio comes back: the boot network, as the kernel would.
fn autojoin() {
    let Some(ssid) = loader_value(&loader_conf(), BOOT_SSID).filter(|s| !s.is_empty()) else { return };
    let Some(mut text) = stored(ssid.as_bytes()) else { return };
    if let Ok(mut pmk) = key(&text) {
        let _ = join(ssid.as_bytes(), &pmk);
        pmk.fill(0);
    }
    // SAFETY: zeros are valid UTF-8.
    unsafe { text.as_bytes_mut().fill(0) };
}

/// loader.conf with the boot network set to `ssid`, its other lines kept;
/// an open network (no `pmk_hex`) has no PMK line.
fn boot_conf(old: &[u8], ssid: &str, pmk_hex: Option<&str>) -> Vec<u8> {
    let mut new = Vec::with_capacity(old.len() + 128);
    for line in lines(old) {
        let key = String::from_utf8_lossy(line).split_once('=').map(|(k, _)| k.trim().to_owned());
        if !key.is_some_and(|k| k == BOOT_SSID || k == BOOT_PMK) {
            new.extend_from_slice(line);
            new.push(b'\n');
        }
    }
    new.extend_from_slice(format!("{BOOT_SSID}=\"{ssid}\"\n").as_bytes());
    if let Some(pmk_hex) = pmk_hex {
        new.extend_from_slice(format!("{BOOT_PMK}=\"{pmk_hex}\"\n").as_bytes());
    }
    new
}

/// Makes a known network the one the kernel joins at boot.
fn boot(hex: &str) -> R {
    let ssid = ssid_arg(hex)?;
    if !ssid.iter().all(|&b| (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\') {
        return fail("this SSID can't be written to loader.conf (printable ASCII without \" or \\ only)");
    }
    let ssid = String::from_utf8(ssid).unwrap_or_default();
    let pmk = stored(ssid.as_bytes()).ok_or_else(|| Fail::Msg("Join the network once first".into(), 1))?;
    key(&pmk)?.fill(0);
    let pmk = (pmk != OPEN).then_some(pmk);
    let conf = Path::new(LOADER_CONF);
    if conf.is_file() && !Path::new(LOADER_BACKUP).is_file() {
        run(&mut cmd("cp", &["-p", LOADER_CONF, LOADER_BACKUP]))?;
    }
    let mode = if conf.is_file() { mode_of(conf)? } else { 0o644 };
    let old = read_if_file(conf)?.unwrap_or_default();
    replace(conf, &boot_conf(&old, &ssid, pmk.as_deref()), mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssid_args() {
        assert_eq!(ssid_arg("6869").ok(), Some(b"hi".to_vec()));
        assert!(matches!(ssid_arg(""), Err(Fail::Msg(_, 2))));
        assert!(matches!(ssid_arg("6G"), Err(Fail::Msg(_, 2))));
        assert!(matches!(ssid_arg("ABCD"), Err(Fail::Msg(_, 2))));
        assert!(matches!(ssid_arg("686"), Err(Fail::Msg(_, 2))));
        assert!(matches!(ssid_arg(&"61".repeat(33)), Err(Fail::Msg(_, 2))));
        assert!(pmk_arg(&"ab".repeat(32)).is_ok());
        assert!(pmk_arg(&"ab".repeat(31)).is_err());
    }

    #[test]
    fn loader_values() {
        let conf = "a=1\nhw.apple_n1.ssid=\"Old\"\n # x\n  hw.apple_n1.ssid = \"Home Net\"  \nhw.apple_n1.ssid2=\"No\"\n";
        assert_eq!(loader_value(conf, BOOT_SSID).as_deref(), Some("Home Net"));
        assert_eq!(loader_value(conf, BOOT_PMK), None);
    }

    #[test]
    fn boot_conf_replaces_the_network() {
        let old = b"kern.x=1\nhw.apple_n1.ssid=\"Old\"\n  hw.apple_n1.pmk = \"aa\"\nhw.apple_n1.other=1\nlast=2";
        let new = boot_conf(old, "Home", Some("bb"));
        assert_eq!(String::from_utf8(new).unwrap(), "kern.x=1\nhw.apple_n1.other=1\nlast=2\nhw.apple_n1.ssid=\"Home\"\nhw.apple_n1.pmk=\"bb\"\n");
        assert_eq!(boot_conf(b"", "H", Some("cc")), b"hw.apple_n1.ssid=\"H\"\nhw.apple_n1.pmk=\"cc\"\n");
        // An open network: the old PMK goes, no new one.
        assert_eq!(boot_conf(old, "Cafe", None), b"kern.x=1\nhw.apple_n1.other=1\nlast=2\nhw.apple_n1.ssid=\"Cafe\"\n");
        assert_eq!(key(OPEN).ok(), Some(vec![0; 32]));
        assert!(key("opens").is_err());
    }
}
