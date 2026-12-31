//! One loop owns the modem. The window, the tray and `router run` only send
//! commands and show the latest snapshot.
use crate::{
    Link, Links,
    config::{self, Config},
    failover, modem, os,
    phone::{self, Call, CallState, Position, Sms},
    probe,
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
const CALL_TICKS: u32 = 2;
/// A caller should not wait seconds for the sound.
const CALL_TICK: Duration = Duration::from_millis(400);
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
    /// Gigabytes, zero for none, and when the plan starts again.
    Plan(u32, usage::Plan),
    /// Bytes the carrier already counted in this period.
    Used(u64),
    /// Asks the carrier and remembers the code.
    Ussd(String),
    SendSms(String, String),
    DeleteSms(Vec<u32>),
    SmsSeen,
    Gps(bool),
    Dial(String),
    Answer,
    HangUp,
    Tone(char),
    Mute(bool),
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
    /// None until the SIM memory was read.
    pub sms: Option<Vec<Sms>>,
    /// What the carrier answered.
    pub reply: String,
    /// Outer None while GPS is off, inner None without a fix.
    pub gps: Option<Option<Position>>,
    pub call: Option<Call>,
    pub muted: bool,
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
    /// Without `roaming` the system must refuse a foreign network, if it can.
    fn up(&mut self, apn: &str, roaming: bool) -> Result<(), String>;
    fn down(&mut self) -> Result<(), String>;
    fn status(&mut self) -> Result<modem::Status, String>;
    fn usb_mode(&mut self) -> Option<u16>;
    fn set_usb_mode(&mut self, mode: u16) -> Result<(), String>;
    /// The AT channel, for messages, calls and position.
    fn phone(&mut self) -> Result<Box<dyn modem::Port>, String> {
        Err("No modem.".into())
    }
    /// Makes the modem's network card usable. Only Windows needs help with that.
    fn install_adapter(&mut self) -> Result<(), String> {
        Ok(())
    }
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
    fn up(&mut self, apn: &str, roaming: bool) -> Result<(), String> {
        os::lte_up(apn, roaming)
    }
    fn down(&mut self) -> Result<(), String> {
        os::lte_down()
    }
    #[cfg(windows)]
    fn install_adapter(&mut self) -> Result<(), String> {
        os::install_adapter()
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
    fn phone(&mut self) -> Result<Box<dyn modem::Port>, String> {
        os::serial_free()?;
        modem::find()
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
    #[cfg(feature = "calls")]
    sound: Option<crate::audio::Bridge>,
    /// Sound failed in this call, so do not try again.
    silent: bool,
    /// The microphone may open for a call dialed (true) or answered (false) here.
    accepted: Option<bool>,
    installed: bool,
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
            #[cfg(feature = "calls")]
            sound: None,
            silent: false,
            accepted: None,
            installed: false,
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
            let mut wait = next.saturating_duration_since(Instant::now());
            if self.state.call.is_some() {
                wait = wait.min(CALL_TICK);
            }
            match commands.recv_timeout(wait) {
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(command) => {
                    self.state.busy = busy(&command);
                    publish(&self.state);
                    self.handle(command);
                    self.state.busy = "";
                    self.refresh();
                }
                Err(RecvTimeoutError::Timeout) if Instant::now() < next => self.read_call(),
                Err(RecvTimeoutError::Timeout) => {
                    self.tick(&mut publish);
                    next = Instant::now() + TICK;
                }
            }
            publish(&self.state);
        }
        if self.state.call.is_some() || self.state.gps.is_some() {
            let _ = self.hang_up();
            let _ = self.gps(false);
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
            self.install_adapter(links.as_ref());
            self.read_modem();
            self.read_sms();
            self.read_gps();
        }
        if self.ticks.is_multiple_of(CALL_TICKS) {
            self.read_call();
            // A call that never started must not open the microphone for the next one.
            if self.state.call.is_none() {
                self.accepted = None;
            }
        }
        let reason = if self.over_limit() {
            Some(LIMIT)
        } else if !self.manual && self.usage.is_none() {
            Some(UNCOUNTED)
        } else if !self.manual && self.roaming() {
            Some(ROAMING)
        } else {
            None
        };
        if let Some(reason) = reason
            && links
                .as_ref()
                .is_some_and(|links| links.lte.as_ref().is_some_and(|lte| lte.up))
        {
            self.manual = false;
            self.policy.reset(false);
            self.state.message = self.disconnect().err().unwrap_or_else(|| reason.into());
            self.refresh();
            return;
        }
        if probe_due && let Some(links) = links {
            self.check_primary(&links, publish);
        }
    }

    /// Once for every time the modem appears, so a failure does not repeat.
    fn install_adapter(&mut self, links: Option<&Links>) {
        if self.state.usb_mode != Some(modem::NETWORK_CARD) {
            self.installed = false;
        } else if !self.installed && links.is_some_and(|links| links.lte.is_none()) {
            self.installed = true;
            if let Err(error) = self.system.install_adapter() {
                self.state.message = error;
            }
        }
    }

    fn sim_ready(&self) -> bool {
        self.state
            .modem
            .as_ref()
            .is_some_and(|modem| modem.radio && modem.sim == "READY")
    }

    fn roaming(&self) -> bool {
        (self.state.modem.as_ref()).is_some_and(modem::Status::roaming)
    }

    fn read_sms(&mut self) {
        if !self.sim_ready() {
            self.state.sms = None;
            return;
        }
        // The next round tries again, and a real problem shows as the modem status.
        let Ok(mut list) = self
            .system
            .phone()
            .and_then(|mut port| phone::sms_list(&mut *port))
        else {
            return;
        };
        // Reading marks a message as read in the SIM, so remember what was new.
        let old = self.state.sms.take();
        for sms in &mut list {
            let known = old
                .iter()
                .flatten()
                .find(|old| old.places == sms.places && old.date == sms.date);
            if sms.unread && known.is_none() {
                self.state.message = format!("New message from {}.", sms.from);
            }
            sms.unread |= known.is_some_and(|old| old.unread);
        }
        self.state.sms = Some(list);
    }

    fn gps(&mut self, on: bool) -> Result<(), String> {
        phone::gps_power(&mut *self.system.phone()?, on)?;
        self.state.gps = on.then_some(None);
        Ok(())
    }

    fn read_gps(&mut self) {
        if self.state.gps.is_some()
            && let Ok(position) = self
                .system
                .phone()
                .and_then(|mut port| phone::gps_read(&mut *port))
        {
            self.state.gps = Some(position);
        }
    }

    fn read_call(&mut self) {
        if self.state.call.is_none() && !self.sim_ready() {
            return;
        }
        let Ok(mut port) = self.system.phone() else {
            // An unplugged modem ends the call. A busy port may recover.
            if self.system.usb_mode().is_none() {
                self.end_call();
            }
            return;
        };
        let Ok(call) = phone::call(&mut *port) else {
            return;
        };
        let Some(call) = call else {
            if self.state.call.is_some() {
                self.end_call();
                let _ = phone::sound(&mut *port, false);
                self.state.message = "The call ended.".into();
            }
            return;
        };
        let was = self.state.call.as_ref().map(|old| old.state);
        if call.state == CallState::Incoming && was != Some(CallState::Incoming) {
            if was.is_some() {
                // The earlier call ended between two looks.
                self.end_call();
                let _ = phone::sound(&mut *port, false);
            }
            self.accepted = None;
            self.state.message = format!("{} is calling.", call.number);
        }
        let talking = matches!(call.state, CallState::Active | CallState::Ringing);
        let active = call.state == CallState::Active;
        let accepted = self.accepted == Some(call.outgoing);
        self.state.call = Some(call);
        // The modem can answer on its own. That must not let a caller listen in,
        // also right after a number was dialed here and the call did not start.
        if talking && accepted {
            self.start_sound(&mut *port, active);
        } else if active && was != Some(CallState::Active) {
            self.state.message =
                "This call was not answered here, so the microphone stays off.".into();
        }
    }

    /// The network may offer the ringing tone early. Only a failure in a running
    /// call is final.
    #[cfg(feature = "calls")]
    fn start_sound(&mut self, port: &mut dyn modem::Port, active: bool) {
        if self.sound.as_ref().is_some_and(|sound| !sound.alive()) {
            self.sound = None;
            self.silent = true;
            self.state.message = "The modem's sound port stopped.".into();
        }
        if self.sound.is_some() || self.silent {
            return;
        }
        let bridge = phone::sound(port, true)
            .and_then(|()| modem::sound_port())
            .and_then(crate::audio::Bridge::start);
        match bridge {
            Ok(bridge) => {
                bridge.mute(self.state.muted);
                self.sound = Some(bridge);
            }
            Err(error) if active => {
                self.silent = true;
                self.state.message = format!("The call has no sound: {error}");
            }
            Err(_) => {}
        }
    }

    #[cfg(not(feature = "calls"))]
    fn start_sound(&mut self, _: &mut dyn modem::Port, _: bool) {}

    fn end_call(&mut self) {
        #[cfg(feature = "calls")]
        {
            self.sound = None;
        }
        self.silent = false;
        self.accepted = None;
        self.state.call = None;
        self.state.muted = false;
    }

    fn hang_up(&mut self) -> Result<(), String> {
        if self.state.call.is_some() {
            let mut port = self.system.phone()?;
            phone::hang_up(&mut *port)?;
            self.end_call();
            let _ = phone::sound(&mut *port, false);
        }
        Ok(())
    }

    /// Puts the modem in network card mode. True when it is restarting.
    fn switch_usb(&mut self) -> bool {
        // Without the data folder these are not the settings of this user.
        let allowed = self.config.auto_usb && self.usage.is_some();
        let Some(mode) = self.state.usb_mode.filter(|_| allowed) else {
            return false;
        };
        if mode == modem::NETWORK_CARD {
            self.switched = false;
            return false;
        }
        // The card comes up by itself, and only an administrator can turn it off.
        #[cfg(all(windows, not(test)))]
        if !os::is_admin() {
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
        // Without a SIM the card still has an address, but only the computer and
        // the modem talk over it. That is no connection and no mobile data.
        let no_sim = (self.state.modem.as_ref()).is_some_and(|modem| modem.problem().is_some());
        self.state.lte = !no_sim && links.lte.as_ref().is_some_and(|lte| lte.ready);
        self.state.usb_mode = self.system.usb_mode();
        self.state.manual = self.manual;
        self.state.paused = self.paused;
        self.state.speed = (0, 0);
        match links.lte.as_ref().filter(|lte| lte.up) {
            Some(lte) => {
                let now = Instant::now();
                // Counters restart from zero with the adapter.
                if let Some((received, sent, at)) = self.counters
                    && !no_sim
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
            self.state.period = self.config.used(usage, today);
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
        // A network card connects as soon as it is plugged in. Stop it, or it
        // would use mobile data while the primary works.
        if ok
            && !self.manual
            && !self.policy.active()
            && links.lte.as_ref().is_some_and(|lte| lte.up)
        {
            if let Err(error) = self.disconnect() {
                self.state.message = error;
            }
            self.refresh();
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
        // The settings can be missing with the usage, and the limit with them.
        if self.usage.is_none() && (automatic || self.config.limit > 0) {
            return Err(UNCOUNTED.into());
        }
        let status = self.system.prepare(&self.config.apn)?;
        if let Some(problem) = status.as_ref().and_then(modem::Status::problem) {
            return Err(problem);
        }
        if automatic && status.as_ref().is_some_and(modem::Status::roaming) {
            return Err(ROAMING.into());
        }
        self.system.up(&self.config.apn, !automatic)?;
        let problem = match self.wait_for_internet() {
            Ok(true) => {
                self.restart_hotspot();
                return Ok(());
            }
            Ok(false) => "4G has no internet. Check the signal, data plan and APN.".into(),
            Err(error) => error,
        };
        let cleanup = self.system.down().err().unwrap_or_default();
        Err(format!("{problem} {cleanup}").trim_end().into())
    }

    fn wait_for_internet(&mut self) -> Result<bool, String> {
        for _ in 0..30 {
            if let Some(lte) = self.system.links()?.lte
                && lte.ready
                && self.system.reachable(&lte.link)?
            {
                return Ok(true);
            }
            self.system.wait();
        }
        Ok(false)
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
        // A command without its own result keeps what it reported on the way.
        self.state.message.clear();
        let result = self.apply(command).unwrap_or_else(|error| error);
        if !result.is_empty() {
            self.state.message = result;
        }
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
            Command::Plan(limit, plan) => {
                self.config.limit = limit;
                self.config.plan = plan;
                self.save_config()?;
                Ok("Data plan saved.".into())
            }
            Command::Used(bytes) => {
                let usage = self
                    .usage
                    .as_ref()
                    .ok_or("The data usage file is not readable.")?;
                self.config.set_used(usage, usage::today(), bytes);
                self.save_config()?;
                Ok("Data usage corrected.".into())
            }
            Command::Ussd(code) => {
                self.state.reply = phone::ussd(&mut *self.system.phone()?, &code)?;
                self.config.code = code;
                self.save_config()?;
                Ok(String::new())
            }
            Command::SendSms(number, text) => {
                phone::sms_send(&mut *self.system.phone()?, &number, &text)?;
                Ok(format!("Message sent to {}.", phone::clean_number(&number)))
            }
            Command::DeleteSms(places) => {
                phone::sms_delete(&mut *self.system.phone()?, &places)?;
                self.read_sms();
                Ok("Message deleted.".into())
            }
            Command::SmsSeen => {
                for sms in self.state.sms.iter_mut().flatten() {
                    sms.unread = false;
                }
                Ok(String::new())
            }
            Command::Gps(on) => {
                self.gps(on)?;
                Ok(String::new())
            }
            Command::Dial(number) => {
                if self.state.call.is_some() {
                    return Err("End the current call first.".into());
                }
                phone::dial(&mut *self.system.phone()?, &number)?;
                self.accepted = Some(true);
                // The network lists the call a moment later.
                self.system.wait();
                self.read_call();
                Ok(String::new())
            }
            Command::Answer => {
                phone::answer(&mut *self.system.phone()?)?;
                self.accepted = Some(false);
                self.read_call();
                Ok(String::new())
            }
            Command::HangUp => {
                self.hang_up()?;
                Ok("The call ended.".into())
            }
            Command::Tone(key) => {
                phone::tone(&mut *self.system.phone()?, key)?;
                Ok(String::new())
            }
            Command::Mute(on) => {
                #[cfg(feature = "calls")]
                if let Some(sound) = &self.sound {
                    sound.mute(on);
                }
                self.state.muted = on;
                Ok(String::new())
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
const ROAMING: &str = "The modem is roaming, so automatic failover stays off.";
const LIMIT: &str = "Your data limit is used up. Raise it on the Data page to connect.";
const UNCOUNTED: &str = "The data usage cannot be read, so 4G stays off. Check the data folder and start the program again.";

/// What `Snapshot::busy` says while a message goes out.
pub const SENDING: &str = "Sending the message";

fn busy(command: &Command) -> &'static str {
    match command {
        Command::Connect => "Connecting 4G",
        Command::Disconnect => "Disconnecting 4G",
        Command::Hotspot(Some(_)) => "Starting hotspot",
        Command::Ussd(_) => "Asking the carrier",
        Command::SendSms(..) => SENDING,
        Command::Dial(_) => "Calling",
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
    let mut engine = Engine::new(Real, config);
    if let Some(dir) = config::dir() {
        engine.usage = Some(Usage::load(&dir)?);
        engine.refresh();
    }
    engine.connect(false)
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
        /// The test of the 4G connection cannot run.
        broken: bool,
        up: bool,
        roaming: bool,
        no_sim: bool,
        mode: Option<u16>,
        received: u64,
        answers: std::collections::VecDeque<&'static [u8]>,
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
            if self.broken && link.name == "lte" {
                return Err("cannot test".into());
            }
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
        fn up(&mut self, _: &str, _: bool) -> Result<(), String> {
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
            if !self.roaming {
                return Err("none".into());
            }
            Ok(modem::Status {
                registration: "roaming",
                ..Default::default()
            })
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
        fn phone(&mut self) -> Result<Box<dyn modem::Port>, String> {
            let answer = self.answers.pop_front().ok_or("no answer")?;
            Ok(Box::new(modem::tests::Fake::new(answer)))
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
    fn a_card_without_a_sim_is_no_connection() {
        let mut e = engine(Fake {
            up: true,
            ..online()
        });
        e.state.modem = Some(modem::Status {
            sim: "not inserted".into(),
            ..Default::default()
        });
        e.refresh();
        e.system.received = 5000;
        e.refresh();
        assert!(!e.state.lte);
        assert_eq!(e.state.used, 0);
        // Only what passes after the SIM is ready counts.
        e.state.modem = None;
        e.system.received = 5100;
        e.refresh();
        assert!(e.state.lte);
        assert_eq!(e.state.used, 100);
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
    fn stops_automatic_data_when_roaming_begins() {
        let mut e = engine(Fake {
            primary: false,
            ..online()
        });
        probes(&mut e, 1);
        assert!(e.system.up);
        e.system.roaming = true;
        probes(&mut e, 6);
        assert_eq!(e.system.log, ["up", "down"]);
        assert_eq!(e.state.message, ROAMING);
        // A person may still decide to pay for it.
        e.handle(Command::Connect);
        probes(&mut e, 6);
        assert!(e.system.up);
    }

    #[test]
    fn a_failed_check_does_not_leave_lte_on() {
        let mut e = engine(Fake {
            broken: true,
            ..online()
        });
        assert_eq!(e.apply(Command::Connect), Err("cannot test".into()));
        assert_eq!(e.system.log, ["up", "down"]);
    }

    #[test]
    fn a_call_that_never_started_keeps_the_microphone_off() {
        let mut e = engine(online());
        e.accepted = Some(true);
        for _ in 0..CALL_TICKS {
            e.tick(&mut |_| {});
        }
        assert_eq!(e.accepted, None);
    }

    #[test]
    fn unreadable_usage_keeps_automatic_lte_off() {
        let mut e = engine(Fake {
            primary_ok: false,
            up: true,
            ..online()
        });
        e.usage = None;
        // Adopted from an earlier run, and then an outage.
        e.policy.reset(true);
        probes(&mut e, 10);
        assert_eq!(e.system.log, ["down"]);
        assert_eq!(e.state.message, UNCOUNTED);
        // A person may connect, but not past a limit that cannot be checked.
        assert!(e.apply(Command::Connect).is_ok());
        probes(&mut e, 2);
        assert!(e.system.up);
        e.handle(Command::Disconnect);
        e.config.limit = 1;
        assert_eq!(e.apply(Command::Connect), Err(UNCOUNTED.into()));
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
    fn keeps_new_messages_marked_and_follows_a_call() {
        const NEW: &[u8] = b"OK\r\n+CMGL: 4,0,,26\r\n07917283010010F5040BC87238880900F10000993092516195800AE8329BFD4697D9EC37\r\nOK\r\n";
        const READ: &[u8] = b"OK\r\n+CMGL: 4,1,,26\r\n07917283010010F5040BC87238880900F10000993092516195800AE8329BFD4697D9EC37\r\nOK\r\n";
        let mut e = engine(online());
        e.state.modem = Some(modem::Status {
            radio: true,
            sim: "READY".into(),
            ..Default::default()
        });
        e.system.answers.extend([NEW, READ]);
        e.read_sms();
        assert!(e.state.message.contains("27838890001"));
        e.read_sms();
        assert!(e.state.sms.as_ref().unwrap()[0].unread);
        e.handle(Command::SmsSeen);
        assert!(!e.state.sms.as_ref().unwrap()[0].unread);

        e.system.answers.extend([
            b"+CLCC: 1,1,4,0,0,\"+48123\",145\r\nOK\r\n".as_slice(),
            b"OK\r\nOK\r\n",
        ]);
        e.read_call();
        assert_eq!(e.state.call.as_ref().unwrap().state, CallState::Incoming);
        e.read_call();
        assert_eq!(e.state.call, None);
    }

    #[test]
    fn opens_the_microphone_only_for_calls_accepted_here() {
        const RINGS: &[u8] = b"+CLCC: 1,1,4,0,0,\"+48123\",145\r\nOK\r\n";
        // Sound setup fails on these fakes, which marks the call as silent.
        const ACTIVE: &[u8] = b"+CLCC: 1,1,0,0,0,\"+48123\",145\r\nOK\r\n";
        let ready = modem::Status {
            radio: true,
            sim: "READY".into(),
            ..Default::default()
        };

        let mut e = engine(online());
        e.state.modem = Some(ready.clone());
        e.system.answers.extend([RINGS, ACTIVE]);
        e.read_call();
        e.read_call();
        assert!(!e.silent, "sound was tried for a self answered call");
        assert!(e.state.message.contains("microphone stays off"));

        // The modem answered a caller by itself just after a number was dialed here.
        let mut e = engine(online());
        e.state.modem = Some(ready.clone());
        e.system.answers.extend([b"OK\r\n".as_slice(), ACTIVE]);
        e.handle(Command::Dial("+48123".into()));
        assert!(e.state.call.is_some());
        assert!(!e.silent, "sound was tried for a caller");

        let mut e = engine(online());
        e.state.modem = Some(ready);
        e.system.answers.extend([RINGS, b"OK\r\n", ACTIVE]);
        e.read_call();
        e.handle(Command::Answer);
        assert_eq!(e.silent, cfg!(feature = "calls"));
    }

    #[test]
    fn stops_an_idle_card_even_without_failover() {
        for failover in [true, false] {
            let mut e = engine(online());
            e.config.failover = failover;
            e.system.up = true;
            e.tick(&mut |_| {});
            assert!(!e.system.up, "failover {failover}");
        }
    }

    #[test]
    fn stops_at_the_data_limit() {
        let mut e = engine(online());
        e.handle(Command::Plan(1, usage::Plan::Monthly(1)));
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
        e.handle(Command::Plan(2, usage::Plan::Monthly(1)));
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
