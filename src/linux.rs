use crate::modem;
use std::{fs, path::Path, process::Command};

const UUID: &str = "d363c982-3569-44f7-917b-6fe07d223fa6";
const PROFILE: &str = "sim7600-router-backup";

fn devices() -> Result<(String, Option<String>), String> {
    let mut found = vec![];
    for entry in fs::read_dir("/sys/class/tty")
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("ttyUSB") {
            continue;
        }
        let Ok(device) = entry.path().join("device").canonicalize() else {
            continue;
        };
        let Some(interface) = device.parent() else {
            continue;
        };
        let Some(usb) = interface.parent() else {
            continue;
        };
        let attr = |path: &Path| {
            fs::read_to_string(path)
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        if attr(&usb.join("idVendor")) != "1e0e"
            || attr(&usb.join("idProduct")) != "9001"
            || attr(&interface.join("bInterfaceNumber")) != "02"
        {
            continue;
        }
        let control = fs::read_dir("/sys/class/usbmisc")
            .into_iter()
            .flatten()
            .flatten()
            .find(|e| {
                e.file_name().to_string_lossy().starts_with("cdc-wdm")
                    && e.path()
                        .join("device")
                        .canonicalize()
                        .is_ok_and(|d| d.starts_with(usb))
            })
            .map(|e| e.file_name().to_string_lossy().into_owned());
        found.push((format!("/dev/{name}"), control));
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(
            "No SIM7600 (1e0e:9001, interface 02). Try router ports and router status PORT.".into(),
        ),
        _ => Err("Multiple modems detected. Use router status PORT.".into()),
    }
}

fn nm(args: &[&str]) -> Result<String, String> {
    let out = Command::new("nmcli")
        .env("LC_ALL", "C")
        .args(args)
        .output()
        .map_err(|e| format!("nmcli: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "NetworkManager: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn profile(
    connect: bool,
    device: &str,
    apn: Option<&str>,
    mut call: impl FnMut(&[&str]) -> Result<String, String>,
) -> Result<String, String> {
    let profiles = call(&["-g", "UUID,TYPE,NAME", "connection", "show"])?;
    let existing = profiles
        .lines()
        .find(|line| line.split(':').next() == Some(UUID));
    if let Some(line) = existing {
        if line != format!("{UUID}:gsm:{PROFILE}") {
            return Err("Profile UUID already in use".into());
        }
        if connect {
            return Err(
                "Backup profile already exists. Run router disconnect before reconnecting.".into(),
            );
        }
        call(&["connection", "delete", "uuid", UUID])?;
        return Ok("Backup profile removed".into());
    }
    if !connect {
        return Ok("No router backup profile".into());
    }
    let mut add = vec![
        "connection",
        "add",
        "save",
        "no",
        "type",
        "gsm",
        "ifname",
        device,
        "con-name",
        PROFILE,
        "connection.uuid",
        UUID,
        "connection.autoconnect",
        "no",
        "ipv4.route-metric",
        "32000",
        "ipv6.method",
        "disabled",
        "gsm.home-only",
        "yes",
    ];
    if let Some(value) = apn {
        add.extend(["gsm.apn", value]);
    } else {
        add.extend(["gsm.auto-config", "yes"]);
    }
    call(&add)?;
    if let Err(e) = call(&[
        "--wait",
        "90",
        "connection",
        "up",
        "uuid",
        UUID,
        "ifname",
        device,
    ]) {
        return match call(&["connection", "delete", "uuid", UUID]) {
            Ok(_) => Err(e),
            Err(cleanup) => Err(format!(
                "{e}; cleanup failed: {cleanup}. Run router disconnect."
            )),
        };
    }
    Ok(format!(
        "Backup active on {device} (IPv4 metric 32000). Use router disconnect to stop."
    ))
}

pub fn run(action: &str, apn: Option<&str>) -> Result<String, String> {
    if action == "disconnect" {
        return profile(false, "", None, nm);
    }
    if apn.is_some_and(|s| {
        s.is_empty()
            || s.len() > 100
            || !s
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
    }) {
        return Err("Invalid APN. Use letters, digits, dots and hyphens.".into());
    }
    let (port, control) = devices()?;
    let managed = Command::new("systemctl")
        .args(["is-active", "--quiet", "ModemManager"])
        .status()
        .is_ok_and(|status| status.success());
    if !managed {
        if action == "status" {
            return Ok(format!("AT: {port}\n{}", modem::status(&port)?));
        }
        let result = modem::probe(&port)?;
        if action == "probe" {
            return Ok(format!("AT: {port}\n{result}"));
        }
        if result.sim != "READY" {
            return Err(format!("{result}\nCannot connect: SIM is not ready."));
        }
        return Err("SIM ready. Stop other modem clients, run sudo systemctl start ModemManager, then retry router connect.".into());
    }
    if action == "probe" {
        return Err("ModemManager owns the modem. Use router status.".into());
    }
    let device = control.ok_or("No QMI control device for the SIM7600")?;
    let list = nm(&["-t", "-f", "DEVICE,TYPE,STATE", "device", "status"])?;
    let state = list
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{device}:gsm:")))
        .ok_or("Waiting for NetworkManager to detect the SIM7600. Check mmcli -L.")?;
    if action == "status" {
        return Ok(format!(
            "AT: {port} (managed)\nNetworkManager: {device} {state}"
        ));
    }
    if state != "disconnected" {
        return Err(format!(
            "{device}: {state}. Expected a disconnected GSM device."
        ));
    }
    profile(true, &device, apn, nm)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn temporary_connection_and_cleanup() {
        for fail in [true, false] {
            let mut calls = vec![];
            let result = profile(true, "cdc-wdm0", Some("internet"), |args| {
                calls.push(args.join(" "));
                if fail && args.contains(&"up") {
                    Err("no service".into())
                } else {
                    Ok(String::new())
                }
            });
            assert_eq!(result.is_err(), fail);
            assert!(calls[1].contains("save no"));
            assert!(calls[1].contains("connection.autoconnect no"));
            assert!(calls[1].contains("gsm.apn internet"));
            assert!(calls[2].ends_with("ifname cdc-wdm0"));
            assert_eq!(calls.last().unwrap().contains("delete"), fail);
        }
    }
    #[test]
    fn disconnect_only_owns_one_profile() {
        for (name, owned) in [(PROFILE, true), ("other", false)] {
            let mut deleted = false;
            let result = profile(false, "", None, |args| {
                deleted |= args == ["connection", "delete", "uuid", UUID];
                Ok(format!("{UUID}:gsm:{name}"))
            });
            assert_eq!(result.is_ok(), owned);
            assert_eq!(deleted, owned);
        }
    }
}
