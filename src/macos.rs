//! LTE sits first in the service order and stays disabled until it is needed.
//! Enabling it is then enough to move the traffic and DNS.
use crate::{Link, Links, Lte, modem};
use std::process::Command;

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .env("LC_ALL", "C")
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() {
        Ok(text)
    } else {
        let error = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if error.is_empty() { text } else { error })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Service {
    name: String,
    device: String,
    enabled: bool,
    modem: bool,
}

/// Reads `networksetup -listnetworkserviceorder`: a name line, then a line with
/// the hardware port and device.
fn services(text: &str) -> Vec<Service> {
    let lines: Vec<_> = text.lines().collect();
    lines
        .windows(2)
        .filter_map(|pair| {
            let detail = pair[1].strip_prefix("(Hardware Port: ")?;
            let (port, device) = detail.strip_suffix(')')?.rsplit_once(", Device: ")?;
            let (mark, name) = pair[0].strip_prefix('(')?.split_once(") ")?;
            Some(Service {
                name: name.to_owned(),
                device: device.to_owned(),
                enabled: mark != "*",
                modem: format!("{name}{port}").to_lowercase().contains("simtech"),
            })
        })
        .collect()
}

fn list() -> Result<Vec<Service>, String> {
    run("networksetup", &["-listnetworkserviceorder"]).map(|text| services(&text))
}

/// Interfaces with an IPv4 default route, best one first.
fn default_routes(text: &str) -> Vec<&str> {
    text.lines()
        .filter_map(|line| {
            let field: Vec<_> = line.split_whitespace().collect();
            (field.first() == Some(&"default"))
                .then(|| field.get(3).copied())
                .flatten()
        })
        .collect()
}

/// Bytes in and out, from the link row of `netstat -ibn`.
fn counters(text: &str) -> (u64, u64) {
    text.lines()
        .find(|line| line.contains("<Link#"))
        .and_then(|line| {
            let field: Vec<_> = line.split_whitespace().collect();
            Some((field.get(6)?.parse().ok()?, field.get(9)?.parse().ok()?))
        })
        .unwrap_or_default()
}

fn link(device: &str) -> Link {
    let index = std::ffi::CString::new(device)
        .map(|name| unsafe { libc::if_nametoindex(name.as_ptr()) })
        .unwrap_or(0);
    Link {
        name: device.to_owned(),
        index,
    }
}

pub fn links() -> Result<Links, String> {
    let table = run("netstat", &["-rn", "-f", "inet"])?;
    let routes = default_routes(&table);
    let lte = list()?.into_iter().find(|service| service.modem);
    let primary = routes
        .iter()
        // utun is a VPN. It would reconnect over LTE and look like a recovered line.
        .find(|name| name.starts_with("en") && lte.as_ref().is_none_or(|lte| lte.device != **name))
        .map(|name| link(name));
    Ok(Links {
        primary,
        lte: lte.map(|service| {
            let (received, sent) = run("netstat", &["-ibn", "-I", &service.device])
                .map(|text| counters(&text))
                .unwrap_or_default();
            Lte {
                link: link(&service.device),
                up: service.enabled,
                ready: routes.contains(&service.device.as_str()),
                received,
                sent,
            }
        }),
    })
}

/// Changing services needs an administrator. The GUI asks through the system dialog.
fn admin(args: &[&str]) -> Result<(), String> {
    if unsafe { libc::geteuid() } == 0 {
        return run("networksetup", args).map(drop);
    }
    run("osascript", &["-e", &apple_script(args)]).map(drop)
}

fn apple_script(args: &[&str]) -> String {
    let shell = args.iter().fold("networksetup".to_owned(), |line, arg| {
        format!("{line} '{}'", arg.replace('\'', r"'\''"))
    });
    format!(
        "do shell script \"{}\" with administrator privileges",
        shell.replace('\\', r"\\").replace('"', "\\\"")
    )
}

pub fn lte_up(_apn: &str, _roaming: bool) -> Result<(), String> {
    let services = list()?;
    let lte = services
        .iter()
        .find(|service| service.modem)
        .ok_or("macOS has no network service for the modem. Switch it to ECM in Settings.")?;
    if !services[0].modem {
        let mut order = vec!["-ordernetworkservices", &lte.name];
        order.extend(
            services
                .iter()
                .filter(|service| !service.modem)
                .map(|service| service.name.as_str()),
        );
        admin(&order)?;
    }
    if lte.enabled {
        return Ok(());
    }
    admin(&["-setnetworkserviceenabled", &lte.name, "on"])
}

pub fn lte_down() -> Result<(), String> {
    match list()?.iter().find(|service| service.modem) {
        Some(lte) if lte.enabled => admin(&["-setnetworkserviceenabled", &lte.name, "off"]),
        _ => Ok(()),
    }
}

pub fn modem_status() -> Result<modem::Status, String> {
    modem::status(None)
}

pub fn serial_free() -> Result<(), String> {
    Ok(())
}

/// Apple offers no public way to control Internet Sharing.
pub fn hotspot_start(_ssid: &str, _password: &str) -> Result<(), String> {
    run(
        "open",
        &["x-apple.systempreferences:com.apple.Sharing-Settings.extension"],
    )?;
    Err("macOS lets only you turn this on. Use Internet Sharing in the window that opened.".into())
}

pub fn hotspot_stop() -> Result<(), String> {
    Ok(())
}

pub fn hotspot_clients() -> Option<u32> {
    None
}

pub fn hotspot_saved() -> Option<(String, String)> {
    None
}

#[test]
fn reads_services_routes_and_counters() {
    let list = services(
        "An asterisk (*) denotes that a network service is disabled.\n\
         (1) Wi-Fi\n(Hardware Port: Wi-Fi, Device: en0)\n\n\
         (*) SimTech, Incorporated\n(Hardware Port: SimTech, Incorporated, Device: en7)\n",
    );
    assert_eq!(list.len(), 2);
    assert!(!list[0].modem && list[0].enabled);
    assert_eq!(list[1].name, "SimTech, Incorporated");
    assert_eq!(list[1].device, "en7");
    assert!(list[1].modem && !list[1].enabled);
    let routes = "Destination Gateway Flags Netif Expire\ndefault 192.168.1.1 UGScg en0\ndefault link#20 UCSIg utun3\n127 127.0.0.1 UCS lo0\n";
    assert_eq!(default_routes(routes), ["en0", "utun3"]);
    let bytes = "Name Mtu Network Address Ipkts Ierrs Ibytes Opkts Oerrs Obytes Coll\nen7 1500 <Link#9> aa:bb:cc:dd:ee:ff 10 0 1234 20 0 5678 0\n";
    assert_eq!(counters(bytes), (1234, 5678));
}

#[test]
fn quotes_service_names_for_the_password_dialog() {
    assert_eq!(
        apple_script(&["-x", "Bob's \"LAN\""]),
        r#"do shell script "networksetup '-x' 'Bob'\\''s \"LAN\"'" with administrator privileges"#
    );
}
