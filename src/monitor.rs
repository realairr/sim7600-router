use std::{
    net::{SocketAddr, TcpStream},
    process::ExitCode,
    thread,
    time::Duration,
};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Health {
    Pending,
    Reachable,
    Outage,
}
#[derive(Default)]
struct Monitor {
    failures: u8,
}

impl Monitor {
    fn observe(&mut self, reachable: bool) -> Health {
        if reachable {
            self.failures = 0;
            return Health::Reachable;
        }
        self.failures = self.failures.saturating_add(1);
        if self.failures >= 3 {
            Health::Outage
        } else {
            Health::Pending
        }
    }
}

pub fn run(args: &[String], watch: bool) -> ExitCode {
    let mut targets = Vec::new();
    for input in args {
        match input.parse::<SocketAddr>() {
            Ok(addr) if addr.port() != 0 && !addr.ip().is_unspecified() => targets.push(addr),
            _ => {
                eprintln!("Expected IP:PORT, got {input}");
                return ExitCode::from(2);
            }
        }
    }
    if targets.is_empty() || targets.len() > 8 {
        eprintln!("Specify 1 to 8 TCP endpoints");
        return ExitCode::from(2);
    }
    let mut monitor = Monitor::default();
    let mut previous = None;
    loop {
        let reachable = targets
            .iter()
            .any(|addr| TcpStream::connect_timeout(addr, Duration::from_secs(2)).is_ok());
        if !watch {
            println!(
                "{}",
                if reachable {
                    "Reachable"
                } else {
                    "Unreachable"
                }
            );
            return if reachable {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        let health = monitor.observe(reachable);
        if previous != Some(health) {
            println!(
                "{}",
                match health {
                    Health::Reachable => "Reachable | No backup requested",
                    Health::Pending => "Unreachable | Confirming outage",
                    Health::Outage => "Outage | Monitor only, use router run for failover",
                }
            );
            previous = Some(health);
        }
        thread::sleep(Duration::from_secs(5));
    }
}
#[test]
fn isolated_failures_do_not_trigger_fallback() {
    let mut m = Monitor::default();
    for (ok, expected) in [
        (false, Health::Pending),
        (true, Health::Reachable),
        (false, Health::Pending),
        (false, Health::Pending),
        (false, Health::Outage),
        (true, Health::Reachable),
    ] {
        assert_eq!(m.observe(ok), expected);
    }
}
