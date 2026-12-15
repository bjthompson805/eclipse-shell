//! Bluetooth on FreeBSD's own stack. It has no Secure Simple Pairing, so
//! devices fall back to a legacy PIN, which hcsecd answers from its config;
//! headsets take 0000. The hosts file is the world-readable list of what's
//! paired. Each audio device gets a virtual_oss profile named "bt" plus the
//! address's last six digits (virtual_oss rejects long names), serving
//! /dev/dsp.<profile>; eclipse-shell gives PipeWire a sink for it.

use std::fs;
use std::path::Path;

use crate::{Fail, R, append, cmd, fail, lines, mode_of, output, read_if_file, replace, restart, restart_if_running, run, run_quiet, set_mode, try_run};

const HOSTS: &str = "/etc/bluetooth/hosts";
const SECD: &str = "/etc/bluetooth/hcsecd.conf";
const KEYS: &str = "/var/db/hcsecd.keys";
const HID: &str = "/etc/bluetooth/bthidd.conf";
/// The adapter is there but switched off; lists the USB devices to bring
/// back. The shell's bar looks for it.
const OFF: &str = "/var/run/eclipse-shell-bt.off";

pub fn bt(args: &[&str]) -> R {
    match args {
        ["pair", addr] => pair(address(addr)?, ""),
        ["pair", addr, name] => pair(address(addr)?, name),
        ["forget", addr] => forget(address(addr)?),
        ["audio", state, addr] => audio(state, address(addr)?),
        ["input", state, addr] => input(state, address(addr)?),
        ["power", state] => power(state),
        _ => Err(Fail::Usage),
    }
}

/// A Bluetooth address, lower-case.
fn address<'a>(addr: &'a str) -> R<&'a str> {
    let ok = addr.len() == 17 && addr.bytes().enumerate().all(|(i, b)| if i % 3 == 2 { b == b':' } else { matches!(b, b'0'..=b'9' | b'a'..=b'f') });
    if ok { Ok(addr) } else { Err(Fail::Msg(format!("not a Bluetooth address: {addr}"), 2)) }
}

/// The virtual_oss profile: "bt" and the address's last six digits.
fn profile(addr: &str) -> String {
    let digits: String = addr.chars().filter(|&c| c != ':').collect();
    format!("bt{}", &digits[6..])
}

/// hosts(5) names are one word: other characters become _, 40 at most.
fn host_name(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).take(40).collect()
}

/// Whether a line names `addr` after "bdaddr" (any case) and at least
/// `gap` spaces.
fn names(line: &[u8], addr: &str, gap: usize) -> bool {
    let line = line.to_ascii_lowercase();
    (0..line.len()).any(|i| {
        let Some(rest) = line[i..].strip_prefix(b"bdaddr") else { return false };
        let spaces = rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
        spaces >= gap && rest[spaces..].starts_with(addr.as_bytes())
    })
}

/// `text` without the lines that start with `addr` and a space (any case).
fn drop_lines(text: &[u8], addr: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for line in lines(text) {
        let named = line.len() > addr.len() && line[..addr.len()].eq_ignore_ascii_case(addr.as_bytes()) && line[addr.len()].is_ascii_whitespace();
        if !named {
            out.extend_from_slice(line);
            out.push(b'\n');
        }
    }
    out
}

/// `text` without the `device { ... }` blocks for `addr`, in the layout
/// hcsecd's and bthidd's configs share.
fn drop_blocks(text: &[u8], addr: &str) -> Vec<u8> {
    let trim = |l: &[u8]| -> Vec<u8> { l.iter().copied().skip_while(|b| *b == b' ' || *b == b'\t').collect() };
    let opens = |l: &[u8]| trim(l).strip_prefix(b"device").is_some_and(|r| trim(r).starts_with(b"{"));
    let closes = |l: &[u8]| trim(l).starts_with(b"}");
    let mut out = Vec::with_capacity(text.len());
    // The block being read, and whether it names addr.
    let mut block: Option<(Vec<u8>, bool)> = None;
    for line in lines(text) {
        if opens(line) {
            block = Some(([line, b"\n"].concat(), false));
            continue;
        }
        if let Some((kept, named)) = &mut block {
            kept.extend_from_slice(line);
            kept.push(b'\n');
            *named |= names(line, addr, 1);
            if closes(line) {
                if !*named {
                    out.extend_from_slice(kept);
                }
                block = None;
            }
            continue;
        }
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out
}

/// Rewrites a file, if there is one, through `edit`, keeping its mode.
fn rewrite(path: &str, edit: impl FnOnce(&[u8]) -> Vec<u8>) -> R {
    let path = Path::new(path);
    let Some(text) = read_if_file(path)? else { return Ok(()) };
    replace(path, &edit(&text), mode_of(path)?)
}

fn pair(addr: &str, name: &str) -> R {
    let profile = profile(addr);
    // The profile doubles as an alias.
    let mut name = host_name(name);
    if name.is_empty() {
        name.clone_from(&profile);
    }
    rewrite(HOSTS, |t| drop_lines(t, addr))?;
    append(Path::new(HOSTS), format!("{addr}\t{name} {profile}\n").as_bytes(), 0o644)?;
    set_mode(Path::new(HOSTS), 0o644)?;
    rewrite(SECD, |t| drop_blocks(t, addr))?;
    append(Path::new(SECD), format!("\ndevice {{\n\tbdaddr\t{addr};\n\tname\t\"{name}\";\n\tkey\tnokey;\n\tpin\t\"0000\";\n}}\n").as_bytes(), 0o600)?;
    set_mode(Path::new(SECD), 0o600)?;
    enable("hcsecd")?;
    enable("sdpd")
}

fn forget(addr: &str) -> R {
    audio("off", addr)?;
    input("off", addr)?;
    rewrite(SECD, |t| drop_blocks(t, addr))?;
    rewrite(KEYS, |t| drop_lines(t, addr))?;
    rewrite(HOSTS, |t| drop_lines(t, addr))?;
    restart_if_running("hcsecd")
}

/// Enables a service in rc.conf and (re)starts it.
fn enable(service: &str) -> R {
    run_quiet(&mut cmd("sysrc", &["-q", &format!("{service}_enable=YES")]))?;
    restart(service)
}

/// Whether the process in a pid file is running.
fn running(pid_file: &str) -> bool {
    let pid = fs::read_to_string(pid_file).ok().and_then(|p| p.trim().parse::<libc::pid_t>().ok());
    // SAFETY: signal 0 only asks whether the process exists.
    pid.is_some_and(|p| p > 0 && unsafe { libc::kill(p, 0) } == 0)
}

fn audio(state: &str, addr: &str) -> R {
    let profile = profile(addr);
    let configs = output(&mut cmd("sysrc", &["-n", "virtual_oss_configs"]));
    let mut configs: Vec<&str> = configs.split_whitespace().collect();
    let pid = format!("/var/run/virtual_oss/{profile}.pid");
    match state {
        "on" => {
            run(&mut cmd("kldload", &["-n", "cuse"]))?;
            if !configs.contains(&profile.as_str()) {
                configs.push(&profile);
            }
            // -R /dev/null: a headset's microphone is on the Handsfree
            // profile, which virtual_oss doesn't speak.
            run_quiet(&mut cmd(
                "sysrc",
                &[
                    "-q",
                    "virtual_oss_enable=YES",
                    &format!("virtual_oss_configs={}", configs.join(" ")),
                    &format!("virtual_oss_{profile}=-C 2 -c 2 -r 48000 -b 16 -s 4ms -R /dev/null -P /dev/bluetooth/{profile} -d dsp.{profile}"),
                ],
            ))?;
            if !running(&pid) {
                run_quiet(&mut cmd("service", &["virtual_oss", "start", &profile]))?;
            }
        }
        "off" => {
            if Path::new(&pid).is_file() {
                try_run(&mut cmd("service", &["virtual_oss", "stop", &profile]));
            }
            configs.retain(|c| *c != profile);
            run_quiet(&mut cmd("sysrc", &["-q", &format!("virtual_oss_configs={}", configs.join(" "))]))?;
            try_run(&mut cmd("sysrc", &["-qx", &format!("virtual_oss_{profile}")]));
        }
        _ => return Err(Fail::Usage),
    }
    Ok(())
}

fn input(state: &str, addr: &str) -> R {
    match state {
        "on" => {
            let known = read_if_file(Path::new(HID))?.is_some_and(|t| lines(&t).any(|l| names(l, addr, 0)));
            if !known {
                let query = cmd("bthidcontrol", &["-a", addr, "query"]).stderr(std::process::Stdio::null()).output();
                let Some(query) = query.ok().filter(|o| o.status.success()) else { return fail("the device didn't answer the HID query") };
                let mut text = query.stdout;
                while text.last() == Some(&b'\n') {
                    text.pop();
                }
                text.push(b'\n');
                append(Path::new(HID), &text, 0o644)?;
            }
            enable("bthidd")
        }
        "off" => {
            rewrite(HID, |t| drop_blocks(t, addr))?;
            restart_if_running("bthidd")
        }
        _ => Err(Fail::Usage),
    }
}

/// A ugen device name, "ugen0.3".
fn is_ugen(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix("ugen").and_then(|r| r.split_once('.')).is_some_and(|(bus, dev)| digits(bus) && digits(dev))
}

/// The ugen device in a %location ("bus=0 hubaddr=1 ... ugen=ugen0.3").
fn ugen(location: &str) -> Option<&str> {
    let (_, rest) = location.rsplit_once("ugen=")?;
    let name = rest.split_whitespace().next()?;
    is_ugen(name).then_some(name)
}

/// Power off unconfigures the adapter's USB device, which detaches ng_ubt as
/// unplugging it would; configuring it again has USB probe it afresh.
/// (devctl disable/enable re-probes a USB child outside bus enumeration and
/// panics.)
fn power(state: &str) -> R {
    match state {
        "off" => {
            let names = output(&mut cmd("sysctl", &["-N", "dev.ubt"]));
            let locations: Vec<&str> = names.lines().filter(|n| n.ends_with(".%location")).collect();
            let values = if locations.is_empty() { String::new() } else { output(&mut cmd("sysctl", &[&["-n"], &locations[..]].concat())) };
            let mut ugens: Vec<&str> = values.lines().filter_map(ugen).collect();
            ugens.sort_unstable();
            ugens.dedup();
            if ugens.is_empty() {
                return fail("no Bluetooth adapter to turn off");
            }
            append(Path::new(OFF), ugens.iter().map(|g| format!("{g}\n")).collect::<String>().as_bytes(), 0o644)?;
            for g in ugens {
                try_run(&mut cmd("usbconfig", &["-d", g, "set_config", "255"]));
            }
        }
        "on" => {
            for g in fs::read_to_string(OFF).unwrap_or_default().lines().map(str::trim).filter(|g| is_ugen(g)) {
                try_run(&mut cmd("usbconfig", &["-d", g, "set_config", "0"]));
            }
            let _ = fs::remove_file(OFF);
        }
        _ => return Err(Fail::Usage),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDR: &str = "aa:bb:cc:dd:ee:ff";

    #[test]
    fn addresses() {
        assert!(address(ADDR).is_ok());
        for bad in ["", "AA:BB:CC:DD:EE:FF", "aa:bb:cc:dd:ee", "aa-bb-cc-dd-ee-ff", "aa:bb:cc:dd:ee:ff:", "aa:bb:cc:dd:ee:fg"] {
            assert!(matches!(address(bad), Err(Fail::Msg(_, 2))), "{bad:?}");
        }
        assert_eq!(profile(ADDR), "btddeeff");
        assert_eq!(host_name("My Héadset (2)"), "My_H_adset__2_");
        assert_eq!(host_name(&"x".repeat(50)).len(), 40);
    }

    #[test]
    fn lines_dropped() {
        let text = format!("# hosts\n{ADDR}\tphones btddeeff\nAA:BB:CC:DD:EE:FF other\n{ADDR}x keep\n11:22:33:44:55:66\tkeep\n");
        assert_eq!(String::from_utf8(drop_lines(text.as_bytes(), ADDR)).unwrap(), format!("# hosts\n{ADDR}x keep\n11:22:33:44:55:66\tkeep\n"));
    }

    #[test]
    fn blocks_dropped() {
        let text = format!(
            "# top\n\ndevice {{\n\tbdaddr\t11:22:33:44:55:66;\n\tpin\t\"0000\";\n}}\n\ndevice {{\n\tBDADDR\t{}; # caps\n\tpin\t\"0000\";\n}}\ntail\n",
            ADDR.to_uppercase()
        );
        let out = String::from_utf8(drop_blocks(text.as_bytes(), ADDR)).unwrap();
        assert_eq!(out, "# top\n\ndevice {\n\tbdaddr\t11:22:33:44:55:66;\n\tpin\t\"0000\";\n}\n\ntail\n");
        // An unfinished block is dropped, as awk did.
        assert_eq!(drop_blocks(b"a\ndevice {\n\tbdaddr 1", ADDR), b"a\n");
    }

    #[test]
    fn hid_names() {
        assert!(names(b"\tbdaddr\taa:bb:cc:dd:ee:ff;", ADDR, 1));
        assert!(names(b"bdaddraa:bb:cc:dd:ee:ff", ADDR, 0));
        assert!(!names(b"bdaddraa:bb:cc:dd:ee:ff", ADDR, 1));
        assert!(!names(b"bdaddr 11:22:33:44:55:66", ADDR, 0));
    }

    #[test]
    fn ugens() {
        assert_eq!(ugen("bus=0 hubaddr=1 port=2 devaddr=3 interface=0 ugen=ugen0.3"), Some("ugen0.3"));
        assert_eq!(ugen("ugen=ugen0.3 x"), Some("ugen0.3"));
        assert_eq!(ugen("ugen=ugen0"), None);
        assert_eq!(ugen("ugen=foo; rm"), None);
        assert!(!is_ugen("ugen0.3;"));
    }
}
