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

const HELP: &str = "SIM7600 Router | Preview (no network changes)
  sim7600-router                      Open desktop panel (desktop build)
  sim7600-router check IP:PORT ...    Test TCP reachability once
  sim7600-router watch IP:PORT ...    Watch reachability (monitor only)
  sim7600-router ports                List serial ports
  sim7600-router status PORT          Read SIM and radio status on a free AT port
  sim7600-router simulate up down up  Preview primary link events
  Options: --no-fallback  --no-sim
  sim7600-router --help";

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
        None | Some("-h" | "--help") if args.len() <= 1 => println!("{HELP}"),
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
