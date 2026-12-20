mod modem;
mod monitor;
use std::{env, process::ExitCode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Primary,
    Mobile,
    Offline,
}

fn route(online: bool, automatic: bool, ready: bool) -> Route {
    if online {
        Route::Primary
    } else if automatic && ready {
        Route::Mobile
    } else {
        Route::Offline
    }
}

#[cfg(target_os = "linux")]
mod linux;

const HELP: &str = "SIM7600 Router
  router help                     Show this help
  router ports                    List serial ports
  router status [PORT]            Read status (Linux auto-detects SIM7600)
  router probe                    Temporarily enable radio and check SIM (Linux)
  router connect [APN]            Manually activate backup data via NetworkManager (Linux)
  router disconnect               Remove the router's temporary profile (Linux)
  router check IP:PORT ...        Test TCP reachability once
  router watch IP:PORT ...        Monitor only, no route changes
  router simulate up down up      Simulate failover [--no-fallback] [--no-sim]

With the desktop feature, run router without arguments to open the panel.";

#[cfg(feature = "desktop")]
mod desktop;

fn main() -> ExitCode {
    #[cfg(feature = "desktop")]
    if env::args_os().len() == 1 {
        return match desktop::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    let args: Vec<_> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("help" | "-h" | "--help") if args.len() <= 1 => println!("{HELP}"),
        Some("check" | "watch") => return monitor::run(&args[1..], args[0] == "watch"),
        Some("ports") if args.len() == 1 => {
            return report(modem::ports().map(|ports| {
                if ports.is_empty() {
                    "No serial ports detected".into()
                } else {
                    ports.join("\n")
                }
            }));
        }
        #[cfg(target_os = "linux")]
        Some("status" | "connect" | "probe" | "disconnect") if args.len() == 1 => {
            return report(linux::run(&args[0], None));
        }
        #[cfg(target_os = "linux")]
        Some("connect") if args.len() == 2 => return report(linux::run("connect", Some(&args[1]))),
        #[cfg(not(target_os = "linux"))]
        Some("status" | "connect" | "probe" | "disconnect")
            if args.len() == 1 || args[0] == "connect" =>
        {
            return report(Err(
                "Linux only. For serial diagnostics use router status PORT.".into(),
            ));
        }
        Some("status") if args.len() == 2 => return report(modem::status(&args[1])),
        Some("simulate")
            if args
                .iter()
                .skip(1)
                .all(|s| matches!(s.as_str(), "up" | "down" | "--no-fallback" | "--no-sim"))
                && args.iter().any(|a| a == "up" || a == "down") =>
        {
            let auto = !args.iter().any(|a| a == "--no-fallback");
            let sim = !args.iter().any(|a| a == "--no-sim");
            println!("Simulation only | No modem or routing changes");
            for event in args.iter().skip(1).filter(|a| !a.starts_with("--")) {
                let state = match route(event == "up", auto, sim) {
                    Route::Primary => "Primary | LTE inactive",
                    Route::Mobile => "LTE backup",
                    Route::Offline => "Offline",
                };
                println!("Primary {event:4} -> {state}");
            }
        }
        _ => {
            eprintln!("Invalid arguments.\n{HELP}");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

#[test]
fn fallback_requires_an_outage_and_a_ready_modem() {
    assert_eq!(route(true, true, true), Route::Primary);
    assert_eq!(route(false, true, true), Route::Mobile);
    assert_eq!(route(false, false, true), Route::Offline);
    assert_eq!(route(false, true, false), Route::Offline);
}

fn report(result: Result<String, String>) -> ExitCode {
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
