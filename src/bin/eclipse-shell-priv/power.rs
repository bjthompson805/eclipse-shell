//! Power profiles (powerd, and the AMD CPPC energy preference) and the
//! battery charge limit.

use std::fs;
use std::path::Path;

use crate::{Fail, R, STATE_DIR, cmd, fail, output, replace, restart, root_dir, run_quiet, try_run};

// ---- power profile -----------------------------------------------------------

/// powerd flags per profile, the same on AC and on battery: the profile, not
/// the power source, picks the policy. eclipse-shell reads these exact
/// strings back from rc.conf.
fn flags(profile: &str) -> Option<&'static str> {
    match profile {
        "saver" => Some("-a adaptive -b adaptive"),
        "balanced" => Some("-a hiadaptive -b hiadaptive"),
        "performance" => Some("-a maximum -b maximum"),
        _ => None,
    }
}

pub fn profile(profile: &str) -> R {
    if profile != "apply" {
        let flags = flags(profile).ok_or(Fail::Usage)?;
        run_quiet(&mut cmd("sysrc", &["-q", "powerd_enable=YES", &format!("powerd_flags={flags}")]))?;
        restart("powerd")?;
    }
    set_epp();
    Ok(())
}

/// The AMD CPPC energy/performance preference for rc.conf's profile: 0
/// favours speed, 255 power.
fn set_epp() {
    let current = output(&mut cmd("sysrc", &["-n", "powerd_flags"]));
    let epp = match current.as_str() {
        f if Some(f) == flags("saver") => 192,
        f if Some(f) == flags("performance") => 0,
        _ => 128,
    };
    for name in output(&mut cmd("sysctl", &["-N", "dev.hwpstate_amd"])).lines() {
        let cpu = name.strip_prefix("dev.hwpstate_amd.").and_then(|n| n.strip_suffix(".epp"));
        if cpu.is_some_and(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit())) {
            try_run(&mut cmd("sysctl", &["-q", &format!("{name}={epp}")]));
        }
    }
}

// ---- charge limit ------------------------------------------------------------

/// The settings: the firmware forgets the limit at power-off, so it's kept
/// here and boot writes it again. The battery card reads this file.
const LIMIT_STATE: &str = "/var/db/eclipse-shell/charge-limit";

/// Apple silicon Macs: the SMC's limit (10-99%, 100 for none), which the
/// kernel offers as a sysctl. The SMC keeps it while it has power.
const SMC_LIMIT: &str = "dev.apple_smc.0.battery.charge_limit";

/// ASUS laptops take the limit through the ATK WMI method: the "DEVS" call
/// sets a device's value, "DSTS" asks for its status. The battery charge
/// limit is device 0x00120057.
const WMI_METHOD: &str = r"\_SB.ATKD.WMNB";
const WMI_DSTS: u32 = 0x5354_5344;
const WMI_DEVS: u32 = 0x5356_4544;
const LIMIT_DEVICE: u32 = 0x0012_0057;

#[derive(Debug, PartialEq)]
struct Limit {
    supported: bool,
    enabled: bool,
    end: u32,
    full_when_off: bool,
}

impl Limit {
    fn parse(text: &str) -> Self {
        let get = |key: &str| {
            text.lines().find_map(|l| {
                let mut words = l.split_whitespace();
                if words.next() == Some(key) { words.next() } else { None }
            })
        };
        Limit {
            supported: get("supported") == Some("true"),
            enabled: get("enabled") == Some("true"),
            end: get("end").and_then(|e| e.parse().ok()).unwrap_or(80),
            full_when_off: get("full_when_off") == Some("true"),
        }
    }

    fn text(&self) -> String {
        format!("supported {}\nenabled {}\nend {}\nfull_when_off {}\n", self.supported, self.enabled, self.end, self.full_when_off)
    }

    fn read() -> Self {
        Self::parse(&fs::read_to_string(LIMIT_STATE).unwrap_or_default())
    }

    fn save(&self) -> R {
        root_dir(Path::new(STATE_DIR))?;
        replace(Path::new(LIMIT_STATE), self.text().as_bytes(), 0o644)
    }
}

fn smc() -> bool {
    try_run(&mut cmd("sysctl", &["-q", SMC_LIMIT]))
}

/// One ATK WMI call on the limit device; the firmware's answer. The buffer
/// carries the device id, little-endian, then the value.
fn wmi(method: u32, value: u32) -> Option<String> {
    if !try_run(&mut cmd("kldload", &["-n", "acpi_call"])) {
        return None;
    }
    let device: String = LIMIT_DEVICE.to_le_bytes().iter().map(|b| format!("{b:02x}")).collect();
    let buffer = format!("{device}{value:02x}{:030}", 0);
    Some(output(&mut cmd("acpi_call", &["-p", WMI_METHOD, "-i", "0", "-i", &method.to_string(), "-b", &buffer, "-o", "i"])))
}

/// Writes the limit to the firmware, which says whether it took it.
fn write_limit(limit: &Limit, percent: u32) -> R {
    if !limit.supported {
        return fail("this battery has no charge limit");
    }
    if smc() {
        if !try_run(&mut cmd("sysctl", &["-q", &format!("{SMC_LIMIT}={percent}")])) {
            return fail("the SMC refused the charge limit");
        }
        return Ok(());
    }
    if wmi(WMI_DEVS, percent).as_deref() != Some("1") {
        return fail("the firmware refused the charge limit");
    }
    Ok(())
}

/// 5 to 100, as plain digits.
fn percent(text: &str) -> Option<u32> {
    if text.starts_with('0') || !(1..=3).contains(&text.len()) || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|p| (5..=100).contains(p))
}

pub fn charge_limit(args: &[&str]) -> R {
    let mut limit = Limit::read();
    match args {
        ["probe"] => limit.supported = smc() || wmi(WMI_DSTS, 0).as_deref() == Some("1"),
        ["on"] => {
            write_limit(&limit, limit.end)?;
            limit.enabled = true;
        }
        ["off"] => {
            write_limit(&limit, 100)?;
            limit.enabled = false;
        }
        ["set", text] => {
            let end = percent(text).ok_or_else(|| Fail::Msg("the limit must be 5 to 100".into(), 2))?;
            if limit.enabled {
                write_limit(&limit, end)?;
            }
            limit.end = end;
        }
        ["full-when-off", "on"] => limit.full_when_off = true,
        ["full-when-off", "off"] => limit.full_when_off = false,
        ["apply"] => return if limit.enabled { write_limit(&limit, limit.end) } else { Ok(()) },
        ["release"] => return if limit.enabled && limit.full_when_off { write_limit(&limit, 100) } else { Ok(()) },
        _ => return Err(Fail::Usage),
    }
    limit.save()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percents() {
        assert_eq!(percent("5"), Some(5));
        assert_eq!(percent("80"), Some(80));
        assert_eq!(percent("100"), Some(100));
        for bad in ["", "4", "05", "101", "1000", "-5", "8O", " 80"] {
            assert_eq!(percent(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn limit_round_trip() {
        let limit = Limit::parse("supported true\nenabled true\nend 50\nfull_when_off true\n");
        assert_eq!(limit, Limit { supported: true, enabled: true, end: 50, full_when_off: true });
        assert_eq!(Limit::parse(&limit.text()), limit);
        assert_eq!(Limit::parse(""), Limit { supported: false, enabled: false, end: 80, full_when_off: false });
    }
}
