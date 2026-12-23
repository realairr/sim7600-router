use sim7600_router::{
    config::{self, Config},
    engine::{self, Command},
    modem, monitor, os,
    usage::{self, Usage},
};
use std::{env, io::BufRead, process::ExitCode, sync::mpsc::channel};

const HELP: &str = "SIM7600 Router
  router status [PORT]            Connection, SIM, signal and USB mode
  router connect [APN]            Use mobile data now
  router disconnect               Stop mobile data
  router run [APN]                Automatic failover until Ctrl+C
  router mode rndis|ecm|qmi       Change the USB mode, stored in the modem
  router network auto|4g|3g|2g    Limit the network generation
  router pin                      Unlock the SIM, reads the PIN from stdin
  router hotspot NAME | off       Share over Wi-Fi, reads the password from stdin
  router usage                    Mobile data used in this plan period
  router limit GB DAY | off       Stop at GB, count from DAY of the month
  router ports                    List serial ports
  router probe [PORT]             Turn the radio on briefly and check the SIM
  router check IP:PORT ...        Test TCP reachability once
  router watch IP:PORT ...        Monitor only, no route changes
  router simulate up down up      Simulate failover [--no-fallback] [--no-sim]

router-gui opens the window.";

fn main() -> ExitCode {
    #[cfg(windows)]
    os::system_dlls_only();
    let args: Vec<_> = env::args().skip(1).collect();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let result = match words.as_slice() {
        [] | ["help" | "-h" | "--help"] => Ok(HELP.into()),
        ["check" | "watch", ..] => return monitor::run(&args[1..], args[0] == "watch"),
        ["simulate", events @ ..] if valid_simulation(events) => {
            simulate(events);
            return ExitCode::SUCCESS;
        }
        ["ports"] => modem::ports().map(|ports| {
            if ports.is_empty() {
                "No serial ports detected".into()
            } else {
                ports.join("\n")
            }
        }),
        ["status"] => status(),
        ["status", port] => modem::status(Some(port)).map(|status| status.to_string()),
        ["probe"] => os::serial_free()
            .and_then(|()| modem::probe(None))
            .map(|status| status.to_string()),
        ["probe", port] => modem::probe(Some(port)).map(|status| status.to_string()),
        ["connect"] => connect(&Config::load().apn),
        ["connect", apn] => connect(apn),
        ["disconnect"] => os::lte_down().map(|()| "Mobile data is off".into()),
        ["run"] => run(Config::load()),
        ["run", apn] if config::valid_apn(apn) => run(Config {
            apn: (*apn).into(),
            ..Config::load()
        }),
        ["mode", mode @ ("rndis" | "ecm" | "qmi")] => set_mode(mode),
        ["network", network] if generation(network).is_some() => os::serial_free()
            .and_then(|()| modem::set_network(generation(network).unwrap_or(modem::Network::Auto)))
            .map(|()| format!("Network set to {network}")),
        ["usage"] => usage(),
        ["limit", "off"] => limit(0, 1),
        ["limit", gb, day] => match (gb.parse(), day.parse()) {
            (Ok(gb), Ok(day @ 1..=31)) => limit(gb, day),
            _ => Err("Example: router limit 50 5".into()),
        },
        ["pin"] => os::serial_free()
            .and_then(|()| secret("SIM PIN: "))
            .and_then(|pin| modem::unlock(&pin))
            .map(|()| "The SIM is unlocked".into()),
        ["hotspot", "off"] => os::hotspot_stop().map(|()| "The hotspot is off".into()),
        ["hotspot", name] => secret("Hotspot password: ")
            .and_then(|password| {
                config::check_hotspot(name, &password)?;
                os::hotspot_start(name, &password)
            })
            .map(|()| "The hotspot is on".into()),
        _ => {
            eprintln!("Invalid arguments.\n{HELP}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn status() -> Result<String, String> {
    let links = os::links()?;
    let primary = links.primary.map_or("none".into(), |link| link.name);
    let lte = match links.lte {
        Some(lte) if lte.ready => "connected",
        Some(_) => "standby",
        None => "no network interface",
    };
    let usb = modem::usb_mode().map_or("not connected".into(), |mode| {
        format!("{} ({mode:04x})", modem::mode_name(mode))
    });
    let modem = os::modem_status().map_or_else(|error| error, |status| status.to_string());
    Ok(format!(
        "Primary: {primary}\n4G: {lte}\nModem: {usb}\n{modem}"
    ))
}

fn usage() -> Result<String, String> {
    let config = Config::load();
    let dir = config::dir().ok_or("No home directory.")?;
    let start = usage::period_start(usage::today(), config.reset_day);
    let used = Usage::load(&dir)?.since(start) as f64 / 1e9;
    let limit = match config.limit {
        0 => String::new(),
        gb => format!(" of {gb} GB"),
    };
    Ok(format!(
        "{used:.2} GB{limit} since {:04}-{:02}-{:02}",
        start.0, start.1, start.2
    ))
}

fn limit(limit: u32, reset_day: u8) -> Result<String, String> {
    Config {
        limit,
        reset_day,
        ..Config::load()
    }
    .save()
    .map(|()| "Data plan saved".into())
}

fn connect(apn: &str) -> Result<String, String> {
    if !config::valid_apn(apn) {
        return Err("Invalid APN. Use letters, digits, dots and hyphens.".into());
    }
    engine::connect_once(apn).map(|()| "4G is connected. Use router disconnect to stop.".into())
}

fn set_mode(mode: &str) -> Result<String, String> {
    os::serial_free()?;
    modem::set_usb_mode(match mode {
        "rndis" => modem::RNDIS,
        "ecm" => modem::ECM,
        _ => modem::QMI,
    })?;
    Ok("The modem restarts now. Give it half a minute.".into())
}

fn generation(name: &str) -> Option<modem::Network> {
    modem::Network::ALL
        .into_iter()
        .find(|mode| mode.label().eq_ignore_ascii_case(name))
}

/// Arguments are visible to other users, so secrets come from stdin.
fn secret(prompt: &str) -> Result<String, String> {
    eprint!("{prompt}");
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

fn run(config: Config) -> Result<String, String> {
    let (stop, stopped) = channel();
    ctrlc::set_handler(move || {
        let _ = stop.send(());
    })
    .map_err(|e| e.to_string())?;
    let config = Config {
        failover: true,
        ..config
    };
    let mut last = String::new();
    let (commands, worker) = engine::start(config, move |state| {
        let line = format!(
            "Primary {}: {} | 4G {}{}{}",
            state.primary.as_deref().unwrap_or("none"),
            match state.primary_ok {
                None => "checking",
                Some(true) => "online",
                Some(false) => "down",
            },
            if state.lte { "connected" } else { "standby" },
            if state.message.is_empty() { "" } else { " | " },
            state.message
        );
        if line != last {
            println!("{line}");
            last = line;
        }
    });
    let _ = stopped.recv();
    let _ = commands.send(Command::Quit);
    worker
        .join()
        .map_err(|_| "The failover worker crashed".to_owned())?;
    Ok("Stopped, 4G is off".into())
}

fn valid_simulation(events: &[&str]) -> bool {
    events
        .iter()
        .all(|e| matches!(*e, "up" | "down" | "--no-fallback" | "--no-sim"))
        && events.iter().any(|e| !e.starts_with("--"))
}

fn simulate(events: &[&str]) {
    let fallback = !events.contains(&"--no-fallback") && !events.contains(&"--no-sim");
    println!("Simulation only | No modem or routing changes");
    for event in events.iter().filter(|e| !e.starts_with("--")) {
        let state = match (*event, fallback) {
            ("up", _) => "Primary | 4G inactive",
            (_, true) => "4G backup",
            _ => "Offline",
        };
        println!("Primary {event:4} -> {state}");
    }
}
