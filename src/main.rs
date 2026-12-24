use sim7600_router::{
    config::{self, Config},
    engine::{self, Command},
    modem, monitor, os, phone,
    usage::{self, Plan, Usage},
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
  router limit GB DAY | off       Stop at GB, the plan renews on DAY of the month
  router limit GB DAYS DATE       Same for a plan of DAYS, one started on DATE
  router used GB                  Correct the total to what the carrier says
  router ussd CODE                Ask the carrier, for example *100#
  router sms                      List received messages
  router sms send NUMBER          Send a message, reads the text from stdin
  router sms delete PLACE ...     Delete messages by their place in the SIM
  router gps                      Wait for a position, then turn GPS off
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
        ["limit", "off"] => limit(0, "1"),
        ["limit", gb, plan @ ..] if !plan.is_empty() => gb
            .parse()
            .map_err(|_| "Example: router limit 50 5".into())
            .and_then(|gb| limit(gb, &plan.join(" "))),
        ["used", gb] => used(gb),
        ["ussd", code] => sim_port()
            .and_then(|mut port| phone::ussd(&mut *port, code))
            .map(|answer| clean(&answer)),
        ["sms"] => sim_port()
            .and_then(|mut port| phone::sms_list(&mut *port))
            .map(|list| show(&list)),
        ["sms", "send", number] => ask("Message: ")
            .and_then(|text| phone::sms_send(&mut *sim_port()?, number, &text))
            .map(|()| "Sent".into()),
        ["sms", "delete", places @ ..] if !places.is_empty() => places
            .iter()
            .map(|place| place.parse())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "Use the numbers from router sms".into())
            .and_then(|places| phone::sms_delete(&mut *sim_port()?, &places))
            .map(|()| "Deleted".into()),
        ["gps"] => gps(),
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
    let modem = os::modem_status();
    let problem = modem
        .as_ref()
        .is_ok_and(|status| status.problem().is_some());
    let lte = match links.lte {
        Some(lte) if lte.ready && !problem => "connected",
        Some(_) => "standby",
        None => "no network interface",
    };
    let usb = modem::usb_mode().map_or("not connected".into(), |mode| {
        format!("{} ({mode:04x})", modem::mode_name(mode))
    });
    let modem = modem.map_or_else(|error| error, |status| status.to_string());
    Ok(format!(
        "Primary: {primary}\n4G: {lte}\nModem: {usb}\n{}",
        clean(&modem)
    ))
}

fn usage() -> Result<String, String> {
    let config = Config::load();
    let dir = config::dir().ok_or("No home directory.")?;
    let today = usage::today();
    let used = config.used(&Usage::load(&dir)?, today) as f64 / 1e9;
    let limit = match config.limit {
        0 => String::new(),
        gb => format!(" of {gb} GB"),
    };
    let start = usage::show_date(config.plan.start(today));
    Ok(format!("{used:.2} GB{limit} since {start}"))
}

fn limit(limit: u32, plan: &str) -> Result<String, String> {
    let plan =
        Plan::parse(plan).ok_or("Examples: router limit 50 5, router limit 50 30 2026-12-05")?;
    Config {
        limit,
        plan,
        ..Config::load()
    }
    .save()
    .map(|()| "Data plan saved".into())
}

fn used(gb: &str) -> Result<String, String> {
    let bytes = usage::parse_gb(gb).ok_or("Example: router used 12.5")?;
    let mut config = Config::load();
    let dir = config::dir().ok_or("No home directory.")?;
    config.set_used(&Usage::load(&dir)?, usage::today(), bytes);
    config.save()?;
    usage()
}

fn port() -> Result<Box<dyn modem::Port>, String> {
    os::serial_free()?;
    modem::find()
}

/// The modem answers a plain ERROR without a SIM, so find the reason first.
fn sim_port() -> Result<Box<dyn modem::Port>, String> {
    os::serial_free()?;
    let status = modem::status(None)?;
    if let Some(problem) = status.problem() {
        return Err(problem);
    }
    if !status.radio {
        return Err("The modem's radio is off. router connect turns it on.".into());
    }
    modem::find()
}

/// Text from the network could send control codes to the terminal or reorder
/// what is on the screen.
fn clean(text: &str) -> String {
    let keep = |c: &char| {
        *c == '\n'
            || !(c.is_control()
                || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
    };
    text.chars().filter(keep).collect()
}

fn one_line(text: &str) -> String {
    clean(text).replace('\n', " ")
}

fn show(list: &[phone::Sms]) -> String {
    if list.is_empty() {
        return "No messages".into();
    }
    let line = |sms: &phone::Sms| {
        let places: Vec<_> = sms.places.iter().map(u32::to_string).collect();
        // Indented, so that a message cannot pass for the next entry.
        let text = clean(&sms.text).replace('\n', "\n  ");
        format!(
            "[{}] {} {}\n  {text}",
            places.join(" "),
            sms.date,
            one_line(&sms.from)
        )
    };
    list.iter().map(line).collect::<Vec<_>>().join("\n\n")
}

fn gps() -> Result<String, String> {
    // Ctrl+C must not leave the receiver on.
    let (stop, stopped) = channel();
    ctrlc::set_handler(move || {
        let _ = stop.send(());
    })
    .map_err(|e| e.to_string())?;
    let mut port = port()?;
    phone::gps_power(&mut *port, true)?;
    eprintln!("Looking for satellites, up to two minutes");
    let mut result =
        Err("No position. GPS needs a separate antenna (not the 4G one) and open sky.".into());
    for _ in 0..60 {
        if stopped
            .recv_timeout(std::time::Duration::from_secs(2))
            .is_ok()
        {
            result = Err("Stopped".into());
            break;
        }
        match phone::gps_read(&mut *port) {
            Ok(None) => {}
            Ok(Some(position)) => {
                result = Ok(format!("{position}\n{}", position.time));
                break;
            }
            Err(error) => {
                result = Err(error);
                break;
            }
        }
    }
    phone::gps_power(&mut *port, false)?;
    result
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

/// One line from stdin, shown while it is typed.
fn ask(prompt: &str) -> Result<String, String> {
    eprint!("{prompt}");
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

/// Arguments are visible to other users, so secrets come from stdin.
fn secret(prompt: &str) -> Result<String, String> {
    let hidden = HiddenInput::new();
    let line = ask(prompt);
    if hidden.0.is_some() {
        // The Enter key was not echoed either.
        eprintln!();
    }
    line
}

/// Turns the terminal echo off until dropped. Holds the old setting, or nothing
/// when the input is not a terminal.
#[cfg(unix)]
struct HiddenInput(Option<libc::termios>);

#[cfg(unix)]
impl HiddenInput {
    fn new() -> Self {
        unsafe {
            let mut old = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut old) != 0 {
                return Self(None);
            }
            let mut quiet = old;
            quiet.c_lflag &= !libc::ECHO;
            let set = libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &quiet);
            Self((set == 0).then_some(old))
        }
    }
}

#[cfg(unix)]
impl Drop for HiddenInput {
    fn drop(&mut self) {
        if let Some(old) = &self.0 {
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, old) };
        }
    }
}

#[cfg(windows)]
struct HiddenInput(Option<u32>);

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(which: u32) -> isize;
    fn GetConsoleMode(handle: isize, mode: *mut u32) -> i32;
    fn SetConsoleMode(handle: isize, mode: u32) -> i32;
}

#[cfg(windows)]
const STD_INPUT_HANDLE: u32 = -10_i32 as u32;

#[cfg(windows)]
impl HiddenInput {
    fn new() -> Self {
        const ENABLE_ECHO_INPUT: u32 = 0x4;
        unsafe {
            let input = GetStdHandle(STD_INPUT_HANDLE);
            let mut old = 0;
            let hidden = GetConsoleMode(input, &mut old) != 0
                && SetConsoleMode(input, old & !ENABLE_ECHO_INPUT) != 0;
            Self(hidden.then_some(old))
        }
    }
}

#[cfg(windows)]
impl Drop for HiddenInput {
    fn drop(&mut self) {
        if let Some(old) = self.0 {
            unsafe { SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), old) };
        }
    }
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
            // It can name the sender of a message.
            one_line(&state.message)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_cannot_fake_the_list() {
        let list = [phone::Sms {
            places: vec![1],
            from: "Bank\n[9]".into(),
            date: "2026-12-23 19:00".into(),
            text: "hi\u{1b}[2J\u{202e}\r\n\n[2] 2026-12-23 19:01 +48123".into(),
            unread: true,
        }];
        assert_eq!(
            show(&list),
            "[1] 2026-12-23 19:00 Bank [9]\n  hi[2J\n  \n  [2] 2026-12-23 19:01 +48123"
        );
    }
}
