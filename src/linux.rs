//! NetworkManager does the work. Everything here is a temporary profile, so a
//! reboot always returns to the normal network setup.
use crate::{Link, Links, Lte, modem};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const LTE_UUID: &str = "d363c982-3569-44f7-917b-6fe07d223fa6";
const LTE_NAME: &str = "sim7600-router-backup";
const AP_UUID: &str = "0b0f3c1e-6a53-4c0e-9d5c-2f0e6b1f7a41";
const AP_NAME: &str = "sim7600-router-hotspot";
/// NetworkManager gives Ethernet 100 and Wi-Fi 600. Lower wins.
const METRIC: u32 = 50;

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn names(dir: &str) -> Vec<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

/// The USB device behind a sysfs entry, if it is a SIM7600.
fn usb_parent(entry: &str) -> Option<PathBuf> {
    let device = Path::new(entry).join("device").canonicalize().ok()?;
    device
        .ancestors()
        .take(3)
        .find(|dir| read(dir.join("idVendor")) == "1e0e")
        .map(Path::to_path_buf)
}

fn interface() -> Option<String> {
    names("/sys/class/net")
        .into_iter()
        .find(|name| usb_parent(&format!("/sys/class/net/{name}")).is_some())
}

/// Default routes as (interface, metric), from /proc/net/route.
fn default_routes(table: &str) -> Vec<(String, u32)> {
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let field: Vec<_> = line.split_whitespace().collect();
            // Destination and mask are zero. Flag 1 means up, 0x200 is a reject route.
            let flags = u32::from_str_radix(field.get(3)?, 16).ok()?;
            (field[1] == "00000000" && *field.get(7)? == "00000000" && flags & 0x201 == 1)
                .then(|| Some((field[0].to_owned(), field[6].parse().ok()?)))?
        })
        .collect()
}

pub fn links() -> Result<Links, String> {
    let table = fs::read_to_string("/proc/net/route").map_err(|e| e.to_string())?;
    let routes = default_routes(&table);
    let lte = interface();
    let link = |name: &str| Link {
        name: name.to_owned(),
        index: read(format!("/sys/class/net/{name}/ifindex"))
            .parse()
            .unwrap_or(0),
    };
    let primary = routes
        .iter()
        .filter(|(name, _)| Some(name) != lte.as_ref())
        // A VPN would reconnect over LTE and look like a recovered line.
        .filter(|(name, _)| read(format!("/sys/class/net/{name}/type")) != "65534")
        .min_by_key(|(_, metric)| *metric)
        .map(|(name, _)| link(name));
    Ok(Links {
        primary,
        lte: lte.map(|name| {
            let counter = |kind| {
                read(format!("/sys/class/net/{name}/statistics/{kind}"))
                    .parse()
                    .unwrap_or(0)
            };
            let ready = routes.iter().any(|(route, _)| *route == name);
            Lte {
                link: link(&name),
                up: ready,
                ready,
                received: counter("rx_bytes"),
                sent: counter("tx_bytes"),
            }
        }),
    })
}

fn nm(args: &[&str]) -> Result<String, String> {
    run("nmcli", args, "")
}

fn run(program: &str, args: &[&str], input: &str) -> Result<String, String> {
    let mut child = Command::new(program)
        .env("LC_ALL", "C")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    // Dropping stdin ends the input. A program that ignores it is fine.
    let _ = child
        .stdin
        .take()
        .map(|mut stdin| stdin.write_all(input.as_bytes()));
    let out = child
        .wait_with_output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    }
    let error = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    Err(if error.contains("nsufficient privileges") {
        "NetworkManager refused. Run it with sudo, or from a desktop session.".into()
    } else {
        format!("{program}: {error}")
    })
}

type Call<'a> = &'a mut dyn FnMut(&[&str]) -> Result<String, String>;

/// Deletes our profile. A foreign profile with the same UUID stays.
fn remove(uuid: &str, name: &str, call: Call) -> Result<bool, String> {
    let list = call(&["-g", "UUID,NAME", "connection", "show"])?;
    match list
        .lines()
        .find_map(|line| line.strip_prefix(uuid)?.strip_prefix(':'))
    {
        None => Ok(false),
        Some(found) if found == name => {
            call(&["connection", "delete", "uuid", uuid])?;
            Ok(true)
        }
        Some(_) => Err("Profile UUID already in use".into()),
    }
}

/// `gsm` is none for a network card, otherwise it says whether roaming is allowed.
fn lte_profile(gsm: Option<bool>, device: &str, apn: &str, call: Call) -> Result<(), String> {
    remove(LTE_UUID, LTE_NAME, call)?;
    let metric = METRIC.to_string();
    let mut add = vec![
        "connection",
        "add",
        "save",
        "no",
        "type",
        if gsm.is_some() { "gsm" } else { "ethernet" },
        "ifname",
        device,
        "con-name",
        LTE_NAME,
        "connection.uuid",
        LTE_UUID,
        "connection.autoconnect",
        "no",
        "ipv4.route-metric",
        &metric,
        // The DNS server of a dead line would only time out.
        "ipv4.dns-priority",
        "-50",
        "ipv6.method",
        "disabled",
    ];
    if let Some(roaming) = gsm {
        add.extend(["gsm.home-only", if roaming { "no" } else { "yes" }]);
        if apn.is_empty() {
            add.extend(["gsm.auto-config", "yes"]);
        } else {
            add.extend(["gsm.apn", apn]);
        }
    }
    call(&add)?;
    let up = [
        "--wait",
        "60",
        "connection",
        "up",
        "uuid",
        LTE_UUID,
        "ifname",
        device,
    ];
    if let Err(error) = call(&up) {
        return match remove(LTE_UUID, LTE_NAME, call) {
            Ok(_) => Err(error),
            Err(cleanup) => Err(format!("{error}; cleanup failed: {cleanup}")),
        };
    }
    Ok(())
}

pub fn lte_up(apn: &str, roaming: bool) -> Result<(), String> {
    let table = fs::read_to_string("/proc/net/route").map_err(|e| e.to_string())?;
    let lte = interface().ok_or("No network interface from the modem.")?;
    if let Some((name, metric)) = default_routes(&table)
        .into_iter()
        .find(|(name, metric)| *name != lte && *metric <= METRIC)
    {
        return Err(format!(
            "{name} has route metric {metric}, so 4G cannot take over. Raise it above {METRIC}."
        ));
    }
    if modem::usb_mode() != Some(modem::QMI) {
        return lte_profile(None, &lte, apn, &mut nm);
    }
    if !modem_manager() {
        return Err(
            "QMI mode needs ModemManager. Run sudo systemctl start ModemManager, or switch to RNDIS."
                .into(),
        );
    }
    let device = names("/sys/class/usbmisc")
        .into_iter()
        .find(|name| {
            name.starts_with("cdc-wdm")
                && usb_parent(&format!("/sys/class/usbmisc/{name}")).is_some()
        })
        .ok_or("No QMI control device for the SIM7600")?;
    lte_profile(Some(roaming), &device, apn, &mut nm)
}

pub fn lte_down() -> Result<(), String> {
    let removed = remove(LTE_UUID, LTE_NAME, &mut nm)?;
    // NetworkManager connects a new network card by itself. This stops it until
    // the modem is plugged in again.
    if modem::usb_mode() != Some(modem::QMI)
        && let Some(name) = interface()
        && let Err(error) = nm(&["device", "disconnect", &name])
        && !removed
        && !error.contains("not active")
    {
        return Err(error);
    }
    Ok(())
}

fn modem_manager() -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", "ModemManager"])
        .status()
        .is_ok_and(|status| status.success())
}

/// ModemManager keeps the serial port busy, so ask it instead.
pub fn modem_status() -> Result<modem::Status, String> {
    if !modem_manager() {
        return modem::status(None);
    }
    if modem::usb_mode().is_none() {
        return Err("No modem. Connect the SIM7600 over USB.".into());
    }
    let list = run("mmcli", &["-L", "-K"], "")?;
    for path in list
        .lines()
        .filter_map(|line| value(line, "modem-list.value"))
    {
        let text = run("mmcli", &["-m", path, "-K"], "")?;
        let device = text
            .lines()
            .find_map(|line| value(line, "modem.generic.device "))
            .unwrap_or_default();
        if read(format!("{device}/idVendor")) == "1e0e" {
            return Ok(parse_mmcli(&text));
        }
    }
    Err("ModemManager is still looking for the modem.".into())
}

fn value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (_, value) = line.strip_prefix(key)?.split_once(':')?;
    Some(value.trim()).filter(|value| *value != "--")
}

fn parse_mmcli(text: &str) -> modem::Status {
    let get = |key: &str| text.lines().find_map(|line| value(line, key));
    let state = get("modem.generic.state ").unwrap_or_default();
    let sim = match (
        get("modem.generic.state-failed-reason "),
        get("modem.generic.unlock-required "),
    ) {
        (Some("sim-missing"), _) => "not inserted",
        (_, Some("sim-pin")) => "SIM PIN",
        (_, Some("sim-puk")) => "SIM PUK",
        _ if state == "failed" => "unavailable",
        _ => "READY",
    };
    let technologies = text
        .lines()
        .filter_map(|line| value(line, "modem.generic.access-technologies.value"))
        .collect::<Vec<_>>()
        .join(",");
    modem::Status {
        radio: !matches!(state, "disabled" | "disabling"),
        sim: sim.into(),
        operator: get("modem.3gpp.operator-name ").map(Into::into),
        // ModemManager reports percent of the -113 to -51 dBm range.
        dbm: get("modem.generic.signal-quality.value ")
            .and_then(|value| value.parse::<i32>().ok())
            .filter(|percent| *percent > 0)
            .map(|percent| -113 + percent * 62 / 100),
        technology: if technologies.contains("lte") {
            Some("4G")
        } else if ["umts", "hspa", "hsdpa", "hsupa"]
            .iter()
            .any(|name| technologies.contains(name))
        {
            Some("3G")
        } else if ["gsm", "gprs", "edge"]
            .iter()
            .any(|name| technologies.contains(name))
        {
            Some("2G")
        } else {
            None
        },
        registration: match get("modem.3gpp.registration-state ") {
            Some("home") => "home",
            Some("roaming") => "roaming",
            Some("searching") => "searching",
            Some("denied") => "denied",
            _ => "not registered",
        },
        network: None,
    }
}

/// Name of another program that has this port open. Programs of other users stay
/// hidden without root.
pub fn port_user(port: &str) -> Option<String> {
    let own = std::process::id().to_string();
    names("/proc")
        .into_iter()
        .filter(|pid| pid.bytes().all(|c| c.is_ascii_digit()) && *pid != own)
        .find(|pid| {
            let dir = format!("/proc/{pid}/fd");
            names(&dir).iter().any(|fd| {
                fs::read_link(format!("{dir}/{fd}")).is_ok_and(|file| file == Path::new(port))
            })
        })
        .map(|pid| read(format!("/proc/{pid}/comm")))
}

/// Explains a busy serial port before a command that needs it.
pub fn serial_free() -> Result<(), String> {
    if modem_manager() {
        return Err(
            "ModemManager is using the modem. Run sudo systemctl stop ModemManager first.".into(),
        );
    }
    Ok(())
}

pub fn hotspot_start(ssid: &str, password: &str) -> Result<(), String> {
    remove(AP_UUID, AP_NAME, &mut nm)?;
    let devices = nm(&["-g", "DEVICE,TYPE", "device"])?;
    let wifi = devices
        .lines()
        .find_map(|line| line.strip_suffix(":wifi"))
        .ok_or("This computer has no Wi-Fi adapter for a hotspot.")?;
    hotspot_profile(wifi, ssid, &mut nm)?;
    let secret = format!("802-11-wireless-security.psk:{password}\n");
    let up = [
        "--wait",
        "30",
        "connection",
        "up",
        "uuid",
        AP_UUID,
        "passwd-file",
        "/dev/stdin",
    ];
    if let Err(error) = run("nmcli", &up, &secret) {
        let _ = remove(AP_UUID, AP_NAME, &mut nm);
        return Err(error);
    }
    Ok(())
}

fn hotspot_profile(wifi: &str, ssid: &str, call: Call) -> Result<(), String> {
    call(&[
        "connection",
        "add",
        "save",
        "no",
        "type",
        "wifi",
        "ifname",
        wifi,
        "con-name",
        AP_NAME,
        "connection.uuid",
        AP_UUID,
        "connection.autoconnect",
        "no",
        "ssid",
        ssid,
        "802-11-wireless.mode",
        "ap",
        "802-11-wireless-security.key-mgmt",
        "wpa-psk",
        // Without these NetworkManager also offers the old WPA and TKIP.
        "802-11-wireless-security.proto",
        "rsn",
        "802-11-wireless-security.pairwise",
        "ccmp",
        "802-11-wireless-security.group",
        "ccmp",
        // The password is never stored. It arrives through stdin, because
        // other users can read the arguments of a process.
        "802-11-wireless-security.psk-flags",
        "2",
        "ipv4.method",
        "shared",
        "ipv6.method",
        "disabled",
    ])
    .map(drop)
}

pub fn hotspot_stop() -> Result<(), String> {
    remove(AP_UUID, AP_NAME, &mut nm).map(drop)
}

/// NetworkManager does not count hotspot clients.
pub fn hotspot_clients() -> Option<u32> {
    None
}

pub fn hotspot_saved() -> Option<(String, String)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_default_routes_only() {
        let table = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
            enp1s0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
            usb0\t00000000\t01E1A8C0\t0003\t0\t0\t50\t00000000\t0\t0\t0\n\
            enp1s0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n\
            lo\t00000000\t00000000\t0201\t0\t0\t0\t00000000\t0\t0\t0\n";
        assert_eq!(
            default_routes(table),
            [("enp1s0".to_owned(), 100), ("usb0".to_owned(), 50)]
        );
    }

    #[test]
    fn a_failed_connection_leaves_no_profile() {
        for (fail, roaming, home_only) in [(true, false, "yes"), (false, true, "no")] {
            let mut calls: Vec<String> = vec![];
            let mut exists = false;
            let result = lte_profile(Some(roaming), "cdc-wdm0", "internet", &mut |args| {
                calls.push(args.join(" "));
                exists |= args.contains(&"add");
                match args {
                    ["-g", ..] if exists => Ok(format!("{LTE_UUID}:{LTE_NAME}")),
                    [.., "ifname", _] if fail && args.contains(&"up") => Err("no service".into()),
                    _ => Ok(String::new()),
                }
            });
            assert_eq!(result.is_err(), fail);
            assert!(calls[1].contains("save no type gsm ifname cdc-wdm0"));
            assert!(calls[1].contains("connection.autoconnect no ipv4.route-metric 50"));
            assert!(calls[1].contains("gsm.apn internet"));
            // A person may pay for roaming, automatic failover may not.
            assert!(calls[1].contains(&format!("gsm.home-only {home_only}")));
            assert_eq!(calls.last().unwrap().contains("delete"), fail);
        }
    }

    #[test]
    fn the_hotspot_allows_wpa2_with_aes_only() {
        let mut command = String::new();
        hotspot_profile("wlan0", "Home", &mut |args| {
            command = args.join(" ");
            Ok(String::new())
        })
        .unwrap();
        for setting in ["proto rsn", "pairwise ccmp", "group ccmp", "psk-flags 2"] {
            assert!(command.contains(setting), "{setting} is missing");
        }
    }

    #[test]
    fn removes_only_its_own_profile() {
        for (name, own) in [(LTE_NAME, true), ("other", false)] {
            let mut deleted = false;
            let result = remove(LTE_UUID, LTE_NAME, &mut |args| {
                deleted |= args.contains(&"delete");
                Ok(format!("{LTE_UUID}:{name}"))
            });
            assert_eq!(result.is_ok(), own);
            assert_eq!(deleted, own);
        }
    }

    #[test]
    fn reads_modem_manager() {
        let status = parse_mmcli(
            "modem.3gpp.operator-name                        : Plus\n\
             modem.3gpp.registration-state                   : home\n\
             modem.generic.unlock-required                   : sim-pin2\n\
             modem.generic.state                             : connected\n\
             modem.generic.state-failed-reason               : --\n\
             modem.generic.access-technologies.length        : 1\n\
             modem.generic.access-technologies.value[1]      : lte\n\
             modem.generic.signal-quality.value              : 50\n",
        );
        assert!(status.radio);
        assert_eq!((status.sim.as_str(), status.dbm), ("READY", Some(-82)));
        assert_eq!(status.operator.as_deref(), Some("Plus"));
        assert_eq!(
            (status.technology, status.registration),
            (Some("4G"), "home")
        );
        let status = parse_mmcli(
            "modem.generic.state : failed\nmodem.generic.state-failed-reason : sim-missing\n",
        );
        assert_eq!(status.sim, "not inserted");
    }
}
