//! One loop owns the modem. The window, the tray and `router run` only send
//! commands and show the latest snapshot.
use crate::{
    Link, Links,
    config::{self, Config},
    failover, modem, os, probe,
    usage::{self, Usage},
};
use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_secs(2);
/// The primary connection is tested on every second tick.
const PROBE_TICKS: u32 = 2;
const STATUS_TICKS: u32 = 5;
const SAVE_TICKS: u32 = 15;
/// Days in the usage chart.
const CHART_DAYS: usize = 30;

#[derive(Clone, Debug)]
pub enum Command {
    Connect,
    Disconnect,
    Failover(bool),
    Apn(String),
    Pin(String),
    Network(modem::Network),
    UsbMode(u16),
    AutoUsb(bool),
    Tray(bool),
    /// Gigabytes, zero for none, and the day the plan starts again.
    Limit(u32, u8),
    Folder(PathBuf),
    Hotspot(Option<(String, String)>),
    Quit,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub primary: Option<String>,
    /// Unknown until the first test.
    pub primary_ok: Option<bool>,
    pub usb_mode: Option<u16>,
    pub lte: bool,
    pub modem: Option<modem::Status>,
    /// Why there is no modem status.
    pub modem_error: String,
    /// Bytes per second, down and up.
    pub speed: (u64, u64),
    pub used: u64,
    /// Bytes in the current plan period.
    pub period: u64,
    /// Daily totals, today last.
    pub days: Vec<u64>,
    pub config: Config,
    /// LTE was chosen by hand and stays on.
    pub manual: bool,
    /// Failover waits for the primary to return.
    pub paused: bool,
    /// Connected devices while the hotspot runs, if the system counts them.
    pub hotspot: Option<Option<u32>>,
    pub busy: &'static str,
    pub message: String,
}

/// The system calls the engine needs. Tests replace them.
pub trait System: Send + 'static {
    fn links(&mut self) -> Result<Links, String>;
    fn reachable(&mut self, link: &Link) -> Result<bool, String>;
    fn prepare(&mut self, apn: &str) -> Result<Option<modem::Status>, String>;
    fn up(&mut self, apn: &str) -> Result<(), String>;
    fn down(&mut self) -> Result<(), String>;
    fn status(&mut self) -> Result<modem::Status, String>;
    fn usb_mode(&mut self) -> Option<u16>;
    fn set_usb_mode(&mut self, mode: u16) -> Result<(), String>;
    fn wait(&mut self) {
        thread::sleep(Duration::from_secs(1));
    }
}

pub struct Real;

impl System for Real {
    fn links(&mut self) -> Result<Links, String> {
        os::links()
    }
    fn reachable(&mut self, link: &Link) -> Result<bool, String> {
        probe::reachable(link)
    }
    /// Without a serial port the network card may still work, so that is no error.
    fn prepare(&mut self, apn: &str) -> Result<Option<modem::Status>, String> {
        if os::serial_free().is_err() {
            return os::modem_status().map(Some).or(Ok(None));
        }
        Ok(modem::prepare(apn).ok())
    }
    fn up(&mut self, apn: &str) -> Result<(), String> {
        os::lte_up(apn)
    }
    fn down(&mut self) -> Result<(), String> {
        os::lte_down()
    }
    fn status(&mut self) -> Result<modem::Status, String> {
        os::modem_status()
    }
    fn usb_mode(&mut self) -> Option<u16> {
        modem::usb_mode()
    }
    fn set_usb_mode(&mut self, mode: u16) -> Result<(), String> {
        os::serial_free()?;
        modem::set_usb_mode(mode)
    }
}

pub struct Engine<S> {
    system: S,
    config: Config,
    policy: failover::Policy,
    /// The person pressed Connect, so failover keeps its hands off.
    manual: bool,
    /// The person pressed Disconnect. Failover waits for the primary to return.
    paused: bool,
    /// The modem has just appeared. With no other network there is nothing to wait for.
    fresh: bool,
    /// Sent the switch and waiting for the modem to come back in the new mode.
    switched: bool,
    /// None when the file could not be read, so it is never overwritten.
    usage: Option<Usage>,
    unsaved: bool,
    counters: Option<(u64, u64, Instant)>,
    hotspot: Option<(String, String)>,
    ticks: u32,
    pub state: Snapshot,
}

impl<S: System> Engine<S> {
    pub fn new(system: S, config: Config) -> Self {
        Self {
            state: Snapshot {
                config: config.clone(),
                ..Default::default()
            },
            system,
            config,
            policy: Default::default(),
            manual: false,
            paused: false,
            fresh: true,
            switched: false,
            usage: Some(Usage::default()),
            unsaved: false,
            counters: None,
            hotspot: None,
            ticks: 0,
        }
    }

    /// Runs until Quit or until every sender is gone, then disconnects LTE.
    fn run(mut self, commands: Receiver<Command>, mut publish: impl FnMut(&Snapshot)) -> Self {
        match config::dir().map(|dir| Usage::load(&dir)) {
            Some(Ok(usage)) => self.usage = Some(usage),
            Some(Err(error)) => {
                self.usage = None;
                self.state.message = error;
            }
            None => {}
        }
        // LTE can still be up after a crash. Keep it until the primary proves itself.
        if self.config.failover && self.lte_ready() {
            self.policy.reset(true);
        }
        let mut next = Instant::now();
        loop {
            let wait = next.saturating_duration_since(Instant::now());
            match commands.recv_timeout(wait) {
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(command) => {
                    self.state.busy = busy(&command);
                    publish(&self.state);
                    self.handle(command);
                    self.state.busy = "";
                    self.refresh();
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.tick(&mut publish);
                    next = Instant::now() + TICK;
                }
            }
            publish(&self.state);
        }
        if self.manual || self.policy.active() {
            let _ = self.system.down();
        }
        if self.hotspot.is_some() {
            let _ = os::hotspot_stop();
        }
        self.refresh();
        self.save_usage();
        self.restore_usb();
        self
    }

    fn lte_ready(&mut self) -> bool {
        self.system
            .links()
            .is_ok_and(|links| links.lte.is_some_and(|lte| lte.ready))
    }

    fn tick(&mut self, publish: &mut impl FnMut(&Snapshot)) {
        let status_due = self.ticks.is_multiple_of(STATUS_TICKS);
        let probe_due = self.ticks.is_multiple_of(PROBE_TICKS);
        self.ticks = self.ticks.wrapping_add(1);
        let links = self.refresh();
        if self.ticks.is_multiple_of(SAVE_TICKS) {
            self.save_usage();
        }
        if status_due {
            if self.switch_usb() {
                return;
            }
            self.read_modem();
        }
        if self.over_limit()
            && links
                .as_ref()
                .is_some_and(|links| links.lte.as_ref().is_some_and(|lte| lte.up))
        {
            self.manual = false;
            self.policy.reset(false);
            self.state.message = self.disconnect().err().unwrap_or_else(|| LIMIT.into());
            self.refresh();
            return;
        }
        if probe_due && let Some(links) = links {
            self.check_primary(&links, publish);
        }
    }

    /// Puts the modem in network card mode. True when it is restarting.
    fn switch_usb(&mut self) -> bool {
        let Some(mode) = self.state.usb_mode.filter(|_| self.config.auto_usb) else {
            return false;
        };
        if mode == modem::NETWORK_CARD {
            self.switched = false;
            return false;
        }
        // A modem that ignores the command must not restart forever. ModemManager
        // can connect in QMI mode, so there is no need to fight it.
        if self.switched || (cfg!(target_os = "linux") && os::serial_free().is_err()) {
            return false;
        }
        // Save first. A crash after the switch would otherwise lose the old mode.
        self.config.restore_usb.get_or_insert(mode);
        let result = self
            .save_config()
            .and_then(|()| self.system.set_usb_mode(modem::NETWORK_CARD));
        match result {
            Ok(()) => {
                self.switched = true;
                self.state.modem = None;
                self.state.modem_error = RESTARTING.into();
                true
            }
            Err(error) => {
                self.config.restore_usb = None;
                self.state.message = error;
                false
            }
        }
    }

    fn restore_usb(&mut self) {
        if let Some(mode) = self.config.restore_usb
            && self.system.usb_mode().is_some()
            && self.system.set_usb_mode(mode).is_ok()
        {
            self.config.restore_usb = None;
            let _ = self.save_config();
        }
    }

    fn save_config(&mut self) -> Result<(), String> {
        self.state.config = self.config.clone();
        if cfg!(test) {
            Ok(())
        } else {
            self.config.save()
        }
    }

    fn save_usage(&mut self) {
        if let Some(usage) = self.usage.as_ref().filter(|_| self.unsaved && !cfg!(test))
            && let Some(dir) = config::dir()
        {
            match usage.save(&dir) {
                Ok(()) => self.unsaved = false,
                Err(error) => self.state.message = error,
            }
        }
    }

    fn over_limit(&self) -> bool {
        self.config.limit > 0 && self.state.period >= u64::from(self.config.limit) * 1_000_000_000
    }

    fn refresh(&mut self) -> Option<Links> {
        let links = match self.system.links() {
            Ok(links) => links,
            Err(error) => {
                self.state.message = error;
                return None;
            }
        };
        self.state.primary = links.primary.as_ref().map(|link| link.name.clone());
        self.state.lte = links.lte.as_ref().is_some_and(|lte| lte.ready);
        self.state.usb_mode = self.system.usb_mode();
        self.state.manual = self.manual;
        self.state.paused = self.paused;
        self.state.speed = (0, 0);
        match links.lte.as_ref().filter(|lte| lte.up) {
            Some(lte) => {
                let now = Instant::now();
                // Counters restart from zero with the adapter.
                if let Some((received, sent, at)) = self.counters
                    && lte.received >= received
                    && lte.sent >= sent
                {
                    let (down, up) = (lte.received - received, lte.sent - sent);
                    let seconds = now.duration_since(at).as_secs_f64().max(0.1);
                    self.state.speed =
                        ((down as f64 / seconds) as u64, (up as f64 / seconds) as u64);
                    self.state.used += down + up;
                    if down + up > 0
                        && let Some(usage) = &mut self.usage
                    {
                        usage.add(usage::today(), down, up);
                        self.unsaved = true;
                    }
                }
                self.counters = Some((lte.received, lte.sent, now));
            }
            None => self.counters = None,
        }
        if let Some(usage) = &self.usage {
            let today = usage::today();
            self.state.period = usage.since(usage::period_start(today, self.config.reset_day));
            self.state.days = usage.last(today, CHART_DAYS);
        }
        if self.hotspot.is_some() {
            self.state.hotspot = Some(os::hotspot_clients());
        }
        Some(links)
    }

    fn read_modem(&mut self) {
        match self.system.status() {
            Ok(status) => {
                self.state.modem = Some(status);
                self.state.modem_error.clear();
            }
            Err(error) => {
                self.state.modem = None;
                self.state.modem_error = error;
            }
        }
    }

    fn check_primary(&mut self, links: &Links, publish: &mut impl FnMut(&Snapshot)) {
        let ok = match links.primary.as_ref() {
            None => false,
            Some(link) => match self.system.reachable(link) {
                Ok(ok) => ok,
                Err(error) => {
                    self.state.message = error;
                    return;
                }
            },
        };
        self.state.primary_ok = Some(ok);
        let modem = links.lte.is_some();
        let at_once = self.fresh && modem && links.primary.is_none() && !self.policy.active();
        self.fresh = !modem;
        if ok {
            self.paused = false;
        }
        if !self.config.failover || self.manual || self.paused {
            return;
        }
        let action = if at_once {
            self.policy.reset(true);
            failover::Action::EnableLte
        } else {
            self.policy.observe(ok)
        };
        match action {
            failover::Action::EnableLte => {
                self.state.busy = "Connecting 4G";
                publish(&self.state);
                self.state.message = match self.connect(true) {
                    Ok(()) => "No other internet, so 4G took over.".into(),
                    Err(error) => {
                        self.policy.reset(false);
                        error
                    }
                };
            }
            failover::Action::DisableLte => {
                self.state.message = match self.disconnect() {
                    Ok(()) => "The primary connection is back.".into(),
                    Err(error) => {
                        self.policy.reset(true);
                        error
                    }
                };
            }
            // A network card connects as soon as it is plugged in. Stop it, or
            // it would use mobile data while the primary works.
            failover::Action::None if ok && !self.policy.active() => {
                if links.lte.as_ref().is_some_and(|lte| lte.up)
                    && let Err(error) = self.disconnect()
                {
                    self.state.message = error;
                }
            }
            failover::Action::None => {}
        }
        self.state.busy = "";
        self.refresh();
    }

    /// Brings LTE up and proves it carries traffic. A failure takes it down
    /// again, because a dead LTE route would cut off a working primary.
    fn connect(&mut self, automatic: bool) -> Result<(), String> {
        if self.over_limit() {
            return Err(LIMIT.into());
        }
        let status = self.system.prepare(&self.config.apn)?;
        if let Some(problem) = status.as_ref().and_then(modem::Status::problem) {
            return Err(problem);
        }
        if automatic && status.as_ref().is_some_and(modem::Status::roaming) {
            return Err("The modem is roaming, so automatic failover stays off.".into());
        }
        self.system.up(&self.config.apn)?;
        for _ in 0..30 {
            if let Some(lte) = self.system.links()?.lte
                && lte.ready
                && self.system.reachable(&lte.link)?
            {
                self.restart_hotspot();
                return Ok(());
            }
            self.system.wait();
        }
        let cleanup = self.system.down().err().unwrap_or_default();
        Err(
            format!("4G has no internet. Check the signal, data plan and APN. {cleanup}")
                .trim_end()
                .into(),
        )
    }

    fn disconnect(&mut self) -> Result<(), String> {
        self.system.down()?;
        self.restart_hotspot();
        Ok(())
    }

    /// Windows shares one fixed connection, so follow the one in use.
    fn restart_hotspot(&mut self) {
        if cfg!(windows)
            && let Some((ssid, password)) = self.hotspot.clone()
        {
            let _ = os::hotspot_stop();
            if let Err(error) = os::hotspot_start(&ssid, &password) {
                self.hotspot = None;
                self.state.hotspot = None;
                self.state.message = error;
            }
        }
    }

    fn handle(&mut self, command: Command) {
        let result = self.apply(command);
        self.state.message = result.unwrap_or_else(|error| error);
    }

    fn apply(&mut self, command: Command) -> Result<String, String> {
        match command {
            Command::Connect => {
                self.connect(false)?;
                self.manual = true;
                self.paused = false;
                self.policy.reset(false);
                Ok("4G is connected.".into())
            }
            Command::Disconnect => {
                self.disconnect()?;
                self.manual = false;
                self.paused = true;
                self.policy.reset(false);
                Ok("4G is disconnected.".into())
            }
            Command::Failover(on) => {
                self.config.failover = on;
                self.paused = false;
                // Turning it off keeps a running connection until Disconnect.
                self.manual |= !on && self.policy.active();
                self.policy.reset(false);
                self.save_config()?;
                Ok(String::new())
            }
            Command::Apn(apn) => {
                if !crate::config::valid_apn(&apn) {
                    return Err(
                        "The APN may contain only letters, digits, dots and hyphens.".into(),
                    );
                }
                self.config.apn = apn;
                self.save_config()?;
                Ok("APN saved. It applies to the next connection.".into())
            }
            Command::Pin(pin) => {
                os::serial_free()?;
                modem::unlock(&pin)?;
                self.read_modem();
                Ok("The SIM is unlocked.".into())
            }
            Command::Network(mode) => {
                os::serial_free()?;
                modem::set_network(mode)?;
                self.read_modem();
                Ok(format!("Network set to {}.", mode.label()))
            }
            Command::UsbMode(mode) => {
                // The connection ends with the restart anyway.
                let _ = self.system.down();
                self.manual = false;
                self.policy.reset(false);
                self.system.set_usb_mode(mode)?;
                // A mode chosen by hand stays.
                self.config.auto_usb &= mode == modem::NETWORK_CARD;
                self.config.restore_usb = None;
                self.save_config()?;
                self.state.modem = None;
                self.state.modem_error = RESTARTING.into();
                Ok("The modem restarts now. Give it half a minute.".into())
            }
            Command::AutoUsb(on) => {
                self.config.auto_usb = on;
                self.config.restore_usb = None;
                self.switched = false;
                self.save_config()?;
                Ok(String::new())
            }
            Command::Tray(on) => {
                self.config.tray = on;
                self.save_config()?;
                Ok(String::new())
            }
            Command::Limit(limit, reset_day) => {
                if !(1..=31).contains(&reset_day) {
                    return Err("The reset day is a day of the month, 1 to 31.".into());
                }
                self.config.limit = limit;
                self.config.reset_day = reset_day;
                self.save_config()?;
                Ok("Data plan saved.".into())
            }
            Command::Folder(path) => {
                self.save_usage();
                self.save_config()?;
                config::move_to(&path)?;
                Ok("The data moved to the new folder.".into())
            }
            Command::Hotspot(Some((ssid, password))) => {
                crate::config::check_hotspot(&ssid, &password)?;
                os::hotspot_start(&ssid, &password)?;
                self.config.ssid = ssid.clone();
                self.hotspot = Some((ssid, password));
                self.state.hotspot = Some(None);
                self.save_config()?;
                Ok("The hotspot is on.".into())
            }
            Command::Hotspot(None) => {
                os::hotspot_stop()?;
                self.hotspot = None;
                self.state.hotspot = None;
                Ok("The hotspot is off.".into())
            }
            Command::Quit => Ok(String::new()),
        }
    }
}

const RESTARTING: &str = "The modem is restarting.";
const LIMIT: &str = "Your data limit is used up. Raise it on the Data page to connect.";

fn busy(command: &Command) -> &'static str {
    match command {
        Command::Connect => "Connecting 4G",
        Command::Disconnect => "Disconnecting 4G",
        Command::Hotspot(Some(_)) => "Starting hotspot",
        _ => "Working",
    }
}

pub fn start(
    config: Config,
    publish: impl FnMut(&Snapshot) + Send + 'static,
) -> (Sender<Command>, JoinHandle<()>) {
    let (sender, receiver) = channel();
    let worker = thread::spawn(move || {
        Engine::new(Real, config).run(receiver, publish);
    });
    (sender, worker)
}

/// One-off connect for the command line.
pub fn connect_once(apn: &str) -> Result<(), String> {
    let config = Config {
        apn: apn.into(),
        ..Config::load()
    };
    Engine::new(Real, config).connect(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Lte;

    #[derive(Default)]
    struct Fake {
        primary: bool,
        primary_ok: bool,
        lte_ok: bool,
        up: bool,
        roaming: bool,
        no_sim: bool,
        mode: Option<u16>,
        received: u64,
        log: Vec<&'static str>,
    }

    impl System for Fake {
        fn links(&mut self) -> Result<Links, String> {
            let link = |name: &str| Link {
                name: name.into(),
                index: 1,
            };
            Ok(Links {
                primary: self.primary.then(|| link("eth")),
                lte: Some(Lte {
                    link: link("lte"),
                    up: self.up,
                    ready: self.up,
                    received: self.received,
                    ..Default::default()
                }),
            })
        }
        fn reachable(&mut self, link: &Link) -> Result<bool, String> {
            Ok(if link.name == "eth" {
                self.primary_ok
            } else {
                self.lte_ok
            })
        }
        fn prepare(&mut self, _: &str) -> Result<Option<modem::Status>, String> {
            Ok(Some(modem::Status {
                sim: if self.no_sim { "not inserted" } else { "READY" }.into(),
                registration: if self.roaming { "roaming" } else { "home" },
                ..Default::default()
            }))
        }
        fn up(&mut self, _: &str) -> Result<(), String> {
            self.log.push("up");
            self.up = true;
            Ok(())
        }
        fn down(&mut self) -> Result<(), String> {
            self.log.push("down");
            self.up = false;
            Ok(())
        }
        fn status(&mut self) -> Result<modem::Status, String> {
            Err("none".into())
        }
        fn usb_mode(&mut self) -> Option<u16> {
            self.mode.or(Some(modem::NETWORK_CARD))
        }
        fn set_usb_mode(&mut self, mode: u16) -> Result<(), String> {
            self.log
                .push(if mode == modem::QMI { "qmi" } else { "card" });
            self.mode = Some(mode);
            Ok(())
        }
        fn wait(&mut self) {}
    }

    fn engine(system: Fake) -> Engine<Fake> {
        Engine::new(system, Config::default())
    }

    fn probes(engine: &mut Engine<Fake>, count: u32) {
        for _ in 0..count * PROBE_TICKS {
            engine.tick(&mut |_| {});
        }
    }

    fn online() -> Fake {
        Fake {
            primary: true,
            primary_ok: true,
            lte_ok: true,
            ..Default::default()
        }
    }

    #[test]
    fn takes_over_and_returns() {
        let mut e = engine(online());
        probes(&mut e, 4);
        assert!(e.system.log.is_empty());
        // The cable still has a link, only the provider is down.
        e.system.primary_ok = false;
        probes(&mut e, 2);
        assert!(e.system.log.is_empty());
        probes(&mut e, 10);
        assert_eq!(e.system.log, ["up"]);
        assert!(e.state.lte);
        e.system.primary_ok = true;
        probes(&mut e, 4);
        assert_eq!(e.system.log, ["up"]);
        probes(&mut e, 1);
        assert_eq!(e.system.log, ["up", "down"]);
    }

    #[test]
    fn a_missing_primary_is_an_outage() {
        let mut e = engine(Fake {
            primary: false,
            ..online()
        });
        // Nothing else to use, so there is no waiting for three failures.
        probes(&mut e, 1);
        assert_eq!(e.system.log, ["up"]);
        // Later the network disappears for a moment, which must not switch.
        let mut e = engine(online());
        probes(&mut e, 1);
        e.system.primary = false;
        probes(&mut e, 2);
        assert!(e.system.log.is_empty());
        probes(&mut e, 1);
        assert_eq!(e.system.log, ["up"]);
    }

    #[test]
    fn stops_a_network_card_that_connected_by_itself() {
        let mut e = engine(Fake {
            up: true,
            ..online()
        });
        probes(&mut e, 1);
        assert_eq!(e.system.log, ["down"]);
    }

    #[test]
    fn takes_down_lte_without_internet_and_tries_again() {
        let mut e = engine(Fake {
            primary_ok: false,
            lte_ok: false,
            ..online()
        });
        probes(&mut e, 3);
        assert_eq!(e.system.log, ["up", "down"]);
        assert!(e.state.message.starts_with("4G has no internet"));
        probes(&mut e, 3);
        assert_eq!(e.system.log, ["up", "down", "up", "down"]);
    }

    #[test]
    fn never_roams_or_connects_without_a_sim_on_its_own() {
        for (roaming, no_sim) in [(true, false), (false, true)] {
            let mut e = engine(Fake {
                primary_ok: false,
                roaming,
                no_sim,
                ..online()
            });
            probes(&mut e, 4);
            assert!(e.system.log.is_empty());
            assert_eq!(e.apply(Command::Connect).is_ok(), roaming);
        }
    }

    #[test]
    fn respects_manual_choices() {
        let mut e = engine(online());
        e.handle(Command::Connect);
        probes(&mut e, 10);
        assert_eq!(e.system.log, ["up"]);
        e.handle(Command::Disconnect);
        // Disconnected during an outage: stay down until the primary returns.
        e.system.primary_ok = false;
        probes(&mut e, 10);
        assert_eq!(e.system.log, ["up", "down"]);
        e.system.primary_ok = true;
        probes(&mut e, 1);
        e.system.primary_ok = false;
        probes(&mut e, 3);
        assert_eq!(e.system.log, ["up", "down", "up"]);
    }

    #[test]
    fn borrows_the_network_card_mode_and_gives_it_back() {
        let mut e = engine(Fake {
            mode: Some(modem::QMI),
            ..online()
        });
        probes(&mut e, 6);
        if e.system.log.is_empty() {
            return; // ModemManager runs on this computer and keeps the modem.
        }
        assert_eq!(e.system.log, ["card"]);
        assert_eq!(e.config.restore_usb, Some(modem::QMI));
        e.restore_usb();
        assert_eq!(e.system.log, ["card", "qmi"]);
        assert_eq!(e.config.restore_usb, None);
        // A choice made by hand stays after quitting.
        e.handle(Command::UsbMode(modem::QMI));
        e.system.log.clear();
        probes(&mut e, 6);
        e.restore_usb();
        assert!(e.system.log.is_empty());
    }

    #[test]
    fn stops_at_the_data_limit() {
        let mut e = engine(online());
        e.handle(Command::Limit(1, 1));
        e.handle(Command::Connect);
        probes(&mut e, 1);
        assert_eq!(e.system.log, ["up"]);
        e.system.received = 1_000_000_000;
        probes(&mut e, 2);
        assert_eq!(e.system.log, ["up", "down"]);
        assert!(e.apply(Command::Connect).is_err());
        e.system.primary_ok = false;
        probes(&mut e, 5);
        assert_eq!(e.system.log, ["up", "down"]);
        e.handle(Command::Limit(2, 1));
        assert!(e.apply(Command::Connect).is_ok());
    }

    #[test]
    fn quitting_disconnects_and_a_restart_adopts_a_live_connection() {
        let (sender, receiver) = channel();
        sender.send(Command::Quit).unwrap();
        let e = engine(Fake {
            up: true,
            primary_ok: false,
            ..online()
        });
        assert_eq!(e.run(receiver, |_| {}).system.log, ["down"]);
    }
}
