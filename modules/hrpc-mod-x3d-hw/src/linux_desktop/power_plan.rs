//! Generic Linux OS power profile control (UPower/TuneD-PPD DBus, `powerprofilesctl`, `tuned-adm`).

use std::process::Command;

const PPD_BUS: &str = "org.freedesktop.UPower.PowerProfiles";
const PPD_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";

pub fn hrpc_mode_to_ppd(mode: &str) -> Result<&'static str, String> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "silent" | "power-saver" | "powersaver" | "eco" => Ok("power-saver"),
        "balanced" => Ok("balanced"),
        "turbo" | "performance" => Ok("performance"),
        other => Err(format!(
            "unknown mode '{other}' (expected silent|balanced|turbo)"
        )),
    }
}

pub fn ppd_to_hrpc_mode(profile: &str) -> (&'static str, &'static str) {
    let lower = profile.trim().to_ascii_lowercase();
    if lower.contains("power-saver") || lower.contains("powersave") || lower.contains("silent") {
        ("silent", "Silent")
    } else if lower.contains("performance") || lower.contains("throughput") || lower.contains("turbo") {
        ("turbo", "Turbo")
    } else {
        ("balanced", "Balanced")
    }
}

pub fn detect_backend() -> String {
    if busctl_get_active_profile().is_some() {
        return "UPower / TuneD-PPD".to_string();
    }
    if command_stdout("powerprofilesctl", &["get"]).is_some() {
        return "power-profiles-daemon".to_string();
    }
    if command_stdout("tuned-adm", &["active"]).is_some() {
        return "tuned-adm (read-only)".to_string();
    }
    "Linux cpufreq (read-only)".to_string()
}

pub fn get_active_mode() -> (&'static str, &'static str, String) {
    if let Some(p) = busctl_get_active_profile() {
        let (key, label) = ppd_to_hrpc_mode(&p);
        return (key, label, p);
    }
    if let Some(p) = command_stdout("powerprofilesctl", &["get"]) {
        let (key, label) = ppd_to_hrpc_mode(&p);
        return (key, label, p);
    }
    if let Some(out) = command_stdout("tuned-adm", &["active"]) {
        let profile = out
            .split(':')
            .nth(1)
            .map(|s| s.trim().to_string())
            .unwrap_or(out);
        let (key, label) = ppd_to_hrpc_mode(&profile);
        return (key, label, profile);
    }
    if let Ok(epp) = std::fs::read_to_string(
        "/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference",
    ) {
        let raw = epp.trim().to_string();
        let (key, label) = ppd_to_hrpc_mode(&raw);
        return (key, label, raw);
    }
    ("balanced", "Balanced", "balanced".to_string())
}

pub fn set_mode(mode: &str) -> Result<(&'static str, &'static str, String), String> {
    let ppd = hrpc_mode_to_ppd(mode)?;
    let (key, label) = ppd_to_hrpc_mode(ppd);

    if let Ok(out) = Command::new("busctl")
        .args([
            "set-property",
            PPD_BUS,
            PPD_PATH,
            PPD_BUS,
            "ActiveProfile",
            "s",
            ppd,
        ])
        .output()
        && out.status.success()
    {
        return Ok((key, label, ppd.to_string()));
    }

    if let Ok(out) = Command::new("powerprofilesctl")
        .args(["set", ppd])
        .output()
        && out.status.success()
    {
        return Ok((key, label, ppd.to_string()));
    }

    Err(format!(
        "failed to switch Linux power profile to '{ppd}' (UPower.PowerProfiles / powerprofilesctl unavailable)"
    ))
}

fn busctl_get_active_profile() -> Option<String> {
    let raw = command_stdout(
        "busctl",
        &["get-property", PPD_BUS, PPD_PATH, PPD_BUS, "ActiveProfile"],
    )?;
    // Typical output: `s "balanced"`
    let quoted = raw.strip_prefix("s ")?.trim().trim_matches('"');
    if quoted.is_empty() {
        None
    } else {
        Some(quoted.to_string())
    }
}

fn command_stdout(bin: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(bin).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_hrpc_modes_to_ppd_profiles() {
        assert_eq!(hrpc_mode_to_ppd("silent").unwrap(), "power-saver");
        assert_eq!(hrpc_mode_to_ppd("balanced").unwrap(), "balanced");
        assert_eq!(hrpc_mode_to_ppd("turbo").unwrap(), "performance");
        assert!(hrpc_mode_to_ppd("overdrive").is_err());

        assert_eq!(ppd_to_hrpc_mode("power-saver").0, "silent");
        assert_eq!(ppd_to_hrpc_mode("balanced-bazzite").0, "balanced");
        assert_eq!(ppd_to_hrpc_mode("performance").0, "turbo");
    }
}
