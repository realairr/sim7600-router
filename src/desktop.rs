#![cfg_attr(windows, windows_subsystem = "windows")]

mod startup;
mod tray;

use iced::{
    Alignment::Center,
    Color, Element,
    Length::{Fill, FillPortion},
    Size, Task, Theme,
    futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    widget::{
        Column, Space, button, column, container, horizontal_space, row, scrollable, text,
        text_input, toggler,
    },
    window,
};
use sim7600_router::{
    config::{self, Config},
    engine::{self, Command, Snapshot},
    modem::{self, Network},
    pdu,
    phone::CallState,
    usage::{self, Plan},
};
use std::{collections::VecDeque, fs, path::PathBuf, sync::mpsc::Sender, thread::JoinHandle};

fn main() -> iced::Result {
    #[cfg(windows)]
    sim7600_router::os::system_dlls_only();
    let hidden = std::env::args().any(|arg| arg == "--hidden");
    let Some(_lock) = single_instance() else {
        return Ok(());
    };
    #[cfg(windows)]
    if !sim7600_router::os::is_admin() && !std::env::args().any(|arg| arg == "--no-admin") {
        // The copy with administrator rights needs the lock.
        drop(_lock);
        return ask_for_admin();
    }
    #[cfg(windows)]
    startup::update();
    iced::daemon("SIM7600 Router", App::update, App::view)
        .settings(iced::Settings {
            default_text_size: iced::Pixels(13.),
            ..Default::default()
        })
        .theme(|_, _| theme())
        .subscription(|_| window::close_events().map(|_| Message::Closed))
        .run_with(move || App::new(hidden))
}

/// Nothing runs until the user turns the program on. Windows asks only then.
#[cfg(windows)]
fn ask_for_admin() -> iced::Result {
    fn update(declined: &mut bool, (): ()) -> Task<()> {
        *declined = !sim7600_router::os::relaunch_as_admin("");
        if *declined {
            Task::none()
        } else {
            iced::exit()
        }
    }
    fn view(declined: &bool) -> Element<'_, ()> {
        let note = if *declined {
            "Still off. Windows did not get your approval."
        } else {
            ""
        };
        container(
            column![
                text("SIM7600 Router is off").size(20),
                text(
                    "Turning it on needs administrator rights, because the program \
                     switches the 4G network card on and off. Windows will ask you \
                     to approve this."
                )
                .color(DIM),
                button(text("Turn on"))
                    .padding([8, 12])
                    .style(|_, status| solid(status))
                    .on_press(()),
                text(note).size(12).color(RED),
            ]
            .spacing(14)
            .max_width(360),
        )
        .center(Fill)
        .into()
    }
    iced::application("SIM7600 Router", update, view)
        .settings(iced::Settings {
            default_text_size: iced::Pixels(13.),
            ..Default::default()
        })
        .window_size(Size::new(580., 430.))
        .theme(|_| theme())
        .run()
}

/// The second copy asks the first one to open its window, then exits.
fn single_instance() -> Option<Option<fs::File>> {
    let lock = || {
        let dir = config::root()?;
        fs::create_dir_all(&dir).ok()?;
        // Never truncate: as administrator that could empty a linked file.
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("lock"))
            .ok()
    };
    let Some(file) = lock() else {
        return Some(None);
    };
    match file.try_lock() {
        Err(fs::TryLockError::WouldBlock) => {
            config::request_show();
            None
        }
        _ => Some(Some(file)),
    }
}

#[derive(Clone, Debug)]
enum Message {
    State(Box<Snapshot>),
    Tray(String),
    Show,
    Closed,
    Stopped,
    Page(Page),
    Advanced,
    SavePlan,
    ByDays(bool),
    SetUsed,
    Reply(String),
    Delete(Option<Vec<u32>>),
    Key(char),
    Copy(String),
    PickFolder,
    Folder(Option<PathBuf>),
    Send(Command),
    Edit(Field, String),
    SaveApn,
    Unlock,
    Hotspot(bool),
    UsbMode(Option<u16>),
    Startup(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Connection,
    Hotspot,
    Data,
    Settings,
    Messages,
    Calls,
    Gps,
    Network,
    Usb,
}

#[derive(Clone, Copy, Debug)]
enum Field {
    Apn,
    Pin,
    Ssid,
    Password,
    Limit,
    ResetDay,
    PlanDays,
    PlanStart,
    Used,
    Code,
    To,
    Text,
    Number,
}

struct App {
    commands: Sender<Command>,
    worker: Option<JoinHandle<()>>,
    events: UnboundedSender<Message>,
    tray: Option<tray::Tray>,
    tray_failed: bool,
    window: Option<window::Id>,
    page: Page,
    state: Snapshot,
    apn: String,
    pin: String,
    ssid: String,
    password: String,
    limit: String,
    reset_day: String,
    /// The plan lasts a number of days instead of a month.
    by_days: bool,
    plan_days: String,
    plan_start: String,
    used: String,
    code: String,
    to: String,
    text: String,
    /// From the click until the result, so a second click cannot send twice.
    sending: bool,
    number: String,
    /// The message that waits for a second click.
    delete: Option<Vec<u32>>,
    advanced: bool,
    /// Bytes per second, one point for every engine tick.
    speeds: VecDeque<u64>,
    usb_mode: Option<u16>,
    startup: bool,
    note: String,
}

impl App {
    fn new(hidden: bool) -> (Self, Task<Message>) {
        let (events, receiver): (_, UnboundedReceiver<Message>) = unbounded();
        let config = Config::load();
        let (apn, mut ssid, mut password) =
            (config.apn.clone(), config.ssid.clone(), String::new());
        if let Some((name, secret)) = sim7600_router::os::hotspot_saved() {
            (ssid, password) = (name, secret);
        }
        let limit = match config.limit {
            0 => String::new(),
            limit => limit.to_string(),
        };
        let (by_days, reset_day, plan_days, plan_start) = match config.plan {
            Plan::Monthly(day) => (false, day, 30, usage::today()),
            Plan::Days(days, start) => (true, 1, days, start),
        };
        let code = config.code.clone();
        // Start at login is on by default. Without administrator rights the
        // first run cannot set it, so the next one tries again.
        let mut note = String::new();
        #[cfg(windows)]
        let can_set = sim7600_router::os::is_admin();
        #[cfg(not(windows))]
        let can_set = true;
        if can_set && !config::exists() {
            note = match startup::set(true).and_then(|()| config.save()) {
                Ok(()) => "This program now starts at login. Turn that off in Settings.".into(),
                Err(error) => format!("Start at login is off: {error}"),
            };
        }
        let sender = events.clone();
        let mut shown = config::show_requested();
        let (commands, worker) = engine::start(config, move |state| {
            let asked = config::show_requested();
            if asked.is_some() && asked != shown {
                shown = asked;
                let _ = sender.unbounded_send(Message::Show);
            }
            let _ = sender.unbounded_send(Message::State(Box::new(state.clone())));
        });
        let app = Self {
            commands,
            worker: Some(worker),
            events,
            tray: None,
            tray_failed: false,
            window: None,
            page: Page::Connection,
            state: Snapshot::default(),
            apn,
            pin: String::new(),
            ssid,
            password,
            limit,
            reset_day: reset_day.to_string(),
            by_days,
            plan_days: plan_days.to_string(),
            plan_start: usage::show_date(plan_start),
            used: String::new(),
            code,
            to: String::new(),
            text: String::new(),
            sending: false,
            number: String::new(),
            delete: None,
            advanced: false,
            speeds: VecDeque::new(),
            usb_mode: None,
            startup: startup::enabled(),
            note,
        };
        let open = if hidden {
            Task::none()
        } else {
            Task::done(Message::Show)
        };
        (app, Task::batch([Task::stream(receiver), open]))
    }

    fn send(&mut self, command: Command) {
        self.note.clear();
        let _ = self.commands.send(command);
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        // The tray needs a running event loop, so it cannot start in new().
        if self.tray.is_none() && !self.tray_failed {
            let events = self.events.clone();
            match tray::Tray::new(move |id| {
                let _ = events.unbounded_send(Message::Tray(id));
            }) {
                Ok(tray) => self.tray = Some(tray),
                Err(error) => {
                    self.tray_failed = true;
                    self.note = error;
                }
            }
        }
        match message {
            Message::State(state) => {
                let rang = self.incoming();
                let sent = self.state.busy == engine::SENDING && state.busy != engine::SENDING;
                self.state = *state;
                if sent {
                    self.sending = false;
                    // Keep the text when sending failed.
                    if self.state.message.starts_with("Message sent") {
                        self.text.clear();
                    }
                }
                if self.page == Page::Messages && self.window.is_some() && self.unread() > 0 {
                    let _ = self.commands.send(Command::SmsSeen);
                }
                if self.speeds.len() == SPEED_POINTS {
                    self.speeds.pop_front();
                }
                self.speeds
                    .push_back(self.state.speed.0 + self.state.speed.1);
                if let Some(tray) = &mut self.tray {
                    tray.show(self.state.lte);
                }
                if self.incoming() && !rang {
                    (self.page, self.advanced) = (Page::Calls, true);
                    return self.update(Message::Show);
                }
            }
            Message::Tray(id) => match id.as_str() {
                "open" => return self.update(Message::Show),
                "connect" => self.send(self.toggle()),
                _ => return self.quit(),
            },
            Message::Show => {
                if let Some(id) = self.window {
                    return window::gain_focus(id);
                }
                let (id, open) = window::open(window::Settings {
                    size: Size::new(580., 430.),
                    min_size: Some(Size::new(540., 380.)),
                    ..Default::default()
                });
                self.window = Some(id);
                return open.discard();
            }
            Message::Closed => {
                self.window = None;
                self.pin.clear();
                // Without a tray nobody could open or quit it again.
                if self.tray.is_none() || !self.state.config.tray {
                    return self.quit();
                }
            }
            Message::Stopped => return iced::exit(),
            Message::Page(page) => self.page = page,
            Message::Advanced => self.advanced = !self.advanced,
            Message::SavePlan => {
                let limit = self.limit.trim();
                let limit = if limit.is_empty() {
                    Ok(0)
                } else {
                    limit.parse()
                };
                match (limit, Plan::parse(&self.plan_text())) {
                    (Ok(limit), Some(plan)) => self.send(Command::Plan(limit, plan)),
                    (Err(_), _) => self.note = "The limit is a whole number of GB.".into(),
                    _ => self.note = "Use a day from 1 to 31, or a date like 2026-12-05.".into(),
                }
            }
            Message::ByDays(on) => self.by_days = on,
            Message::SetUsed => match usage::parse_gb(&self.used) {
                Some(bytes) => {
                    self.used.clear();
                    self.send(Command::Used(bytes));
                }
                None => self.note = "Enter the used data in GB, for example 12.5.".into(),
            },
            Message::Reply(number) => self.to = number,
            Message::Delete(places) => self.delete = places,
            Message::Key(key) => {
                if self.state.call.is_some() {
                    self.send(Command::Tone(key));
                } else {
                    self.number.push(key);
                }
            }
            Message::Copy(text) => return iced::clipboard::write(text),
            Message::PickFolder => {
                let mut dialog = rfd::AsyncFileDialog::new();
                if let Some(dir) = config::dir() {
                    dialog = dialog.set_directory(dir);
                }
                return Task::perform(dialog.pick_folder(), |folder| {
                    Message::Folder(folder.map(|folder| folder.path().into()))
                });
            }
            Message::Folder(folder) => {
                if let Some(folder) = folder {
                    self.send(Command::Folder(folder));
                }
            }
            Message::Send(command) => {
                self.usb_mode = None;
                self.delete = None;
                self.sending |= matches!(command, Command::SendSms(..));
                self.send(command);
            }
            Message::Edit(field, value) => {
                *match field {
                    Field::Apn => &mut self.apn,
                    Field::Pin => &mut self.pin,
                    Field::Ssid => &mut self.ssid,
                    Field::Password => &mut self.password,
                    Field::Limit => &mut self.limit,
                    Field::ResetDay => &mut self.reset_day,
                    Field::PlanDays => &mut self.plan_days,
                    Field::PlanStart => &mut self.plan_start,
                    Field::Used => &mut self.used,
                    Field::Code => &mut self.code,
                    Field::To => &mut self.to,
                    Field::Text => &mut self.text,
                    Field::Number => &mut self.number,
                } = value;
            }
            Message::SaveApn => self.send(Command::Apn(self.apn.trim().into())),
            Message::Unlock => {
                let pin = std::mem::take(&mut self.pin);
                self.send(Command::Pin(pin));
            }
            Message::Hotspot(on) => {
                let access = on.then(|| (self.ssid.clone(), self.password.clone()));
                self.send(Command::Hotspot(access));
            }
            Message::UsbMode(mode) => self.usb_mode = mode,
            Message::Startup(on) => match startup::set(on) {
                Ok(()) => self.startup = on,
                Err(error) => self.note = format!("Start at login did not change: {error}"),
            },
        }
        Task::none()
    }

    /// Waits for LTE to disconnect without freezing the window.
    fn quit(&mut self) -> Task<Message> {
        let _ = self.commands.send(Command::Quit);
        let Some(worker) = self.worker.take() else {
            return Task::none();
        };
        let events = self.events.clone();
        std::thread::spawn(move || {
            let _ = worker.join();
            let _ = events.unbounded_send(Message::Stopped);
        });
        Task::none()
    }

    fn plan_text(&self) -> String {
        if self.by_days {
            format!("{} {}", self.plan_days.trim(), self.plan_start.trim())
        } else {
            self.reset_day.trim().into()
        }
    }

    fn unread(&self) -> usize {
        let list = self.state.sms.iter().flatten();
        list.filter(|sms| sms.unread).count()
    }

    fn incoming(&self) -> bool {
        let call = self.state.call.as_ref();
        call.is_some_and(|call| call.state == CallState::Incoming)
    }

    fn sim_ready(&self) -> bool {
        let modem = self.state.modem.as_ref();
        modem.is_some_and(|modem| modem.radio && modem.sim == "READY")
    }

    fn toggle(&self) -> Command {
        if self.state.lte {
            Command::Disconnect
        } else {
            Command::Connect
        }
    }

    fn view(&self, _: window::Id) -> Element<'_, Message> {
        let item = |label: String, indent: u16, selected, message| {
            button(text(label))
                .width(Fill)
                .padding(iced::Padding::from([7, 10]).left(10 + indent))
                .style(move |_, status| flat(selected, status))
                .on_press(message)
        };
        let page = |page, label: &str, indent| {
            item(label.into(), indent, self.page == page, Message::Page(page))
        };
        let messages = match self.unread() {
            0 => String::new(),
            count => format!(" ({count})"),
        };
        let mut menu = column![
            page(Page::Connection, "Connection", 0),
            page(Page::Hotspot, "Hotspot", 0),
            page(Page::Data, "Data", 0),
            page(Page::Settings, "Settings", 0),
            item(
                if self.advanced {
                    "Advanced  -".into()
                } else {
                    format!("Advanced{messages}  +")
                },
                0,
                false,
                Message::Advanced
            ),
        ]
        .spacing(3);
        if self.advanced {
            menu = menu
                .push(page(Page::Messages, &format!("Messages{messages}"), 12))
                .push(page(Page::Calls, "Calls", 12))
                .push(page(Page::Gps, "GPS", 12))
                .push(page(Page::Network, "SIM and network", 12))
                .push(page(Page::Usb, "USB mode", 12));
        }
        let page = match self.page {
            Page::Connection => self.connection(),
            Page::Hotspot => self.hotspot(),
            Page::Data => self.data(),
            Page::Settings => self.settings(),
            Page::Messages => self.messages(),
            Page::Calls => self.calls(),
            Page::Gps => self.gps(),
            Page::Network => self.network(),
            Page::Usb => self.usb(),
        };
        let message = if !self.state.busy.is_empty() {
            format!("{}...", self.state.busy)
        } else if self.note.is_empty() {
            self.state.message.clone()
        } else {
            self.note.clone()
        };
        row![
            container(menu)
                .width(148)
                .height(Fill)
                .padding(8)
                .style(|_| container::background(SIDE)),
            column![
                scrollable(page.spacing(10).width(Fill))
                    .spacing(6)
                    .height(Fill),
                text(message).size(12).color(DIM),
            ]
            .spacing(10)
            .padding(14)
        ]
        .into()
    }

    fn connection(&self) -> Column<'_, Message> {
        let state = &self.state;
        // The modem falls back to 3G and 2G by itself, so show the real one.
        let mobile = state.modem.as_ref().and_then(|modem| modem.technology);
        let connected = format!("{} connected", mobile.unwrap_or("4G"));
        let (title, color) = match (state.lte, state.primary_ok) {
            (true, _) => (connected.as_str(), TEXT),
            (_, None) => ("Checking", DIM),
            (_, Some(true)) => ("Online", TEXT),
            (_, Some(false)) => ("No internet", RED),
        };
        let through = match (&state.primary, state.primary_ok) {
            (Some(name), Some(false)) => format!("{name} has no internet"),
            (Some(name), _) => name.clone(),
            (None, _) => "No other network".into(),
        };
        let action = button(text(if state.lte {
            "Disconnect"
        } else {
            "Use 4G now"
        }))
        .padding([9, 16])
        .style(|_, status| solid(status))
        .on_press_maybe(
            (state.busy.is_empty() && state.usb_mode.is_some())
                .then(|| Message::Send(self.toggle())),
        );
        let header = card(
            row![
                column![
                    text(title.to_owned()).size(20).color(color),
                    text(through).size(12).color(DIM)
                ]
                .spacing(3),
                horizontal_space(),
                action
            ]
            .align_y(Center),
        );
        let (speed_down, speed_up) = state.speed;
        let traffic = card(
            row![
                figure("Download", format!("{}/s", bytes(speed_down))),
                figure("Upload", format!("{}/s", bytes(speed_up))),
                figure("This session", bytes(state.used)),
            ]
            .spacing(10),
        );
        let failover = card(
            row![
                column![
                    text("Automatic failover"),
                    text(plan(state)).size(12).color(DIM)
                ]
                .spacing(3),
                horizontal_space(),
                toggler(state.config.failover)
                    .on_toggle(|on| Message::Send(Command::Failover(on)))
                    .style(switch)
            ]
            .align_y(Center),
        );
        column![header, self.modem(), traffic, failover]
    }

    fn modem(&self) -> Element<'_, Message> {
        let state = &self.state;
        let Some(usb_mode) = state.usb_mode else {
            return card(
                column![
                    text("No modem"),
                    text("Connect the SIM7600 over USB").size(12).color(DIM)
                ]
                .spacing(3),
            );
        };
        let Some(modem) = &state.modem else {
            return card(
                column![
                    text(format!("SIM7600, {}", modem::mode_name(usb_mode))),
                    text(if state.modem_error.is_empty() {
                        "Reading the modem"
                    } else {
                        &state.modem_error
                    })
                    .size(12)
                    .color(DIM)
                ]
                .spacing(3),
            );
        };
        let detail = if !modem.radio {
            "Radio off, it turns on when you connect".into()
        } else if let Some(problem) = modem.problem() {
            problem
        } else {
            match modem.dbm {
                Some(dbm) => format!("{dbm} dBm, {}", modem.registration),
                None => modem.registration.into(),
            }
        };
        let bars = (0..4u8).fold(row![].spacing(3).align_y(iced::Alignment::End), |row, i| {
            let color = if i < modem.bars() { TEXT } else { LINE };
            row.push(
                container(Space::new(5, 6 + 5 * u16::from(i)))
                    .style(move |_| container::background(color)),
            )
        });
        card(
            row![
                column![
                    text(modem.operator.as_deref().unwrap_or("SIM7600")),
                    text(detail).size(12).color(DIM)
                ]
                .spacing(3),
                horizontal_space(),
                text(modem.technology.unwrap_or_default()).size(16),
                bars
            ]
            .spacing(12)
            .align_y(Center),
        )
    }

    fn hotspot(&self) -> Column<'_, Message> {
        let state = match self.state.hotspot {
            None => "Off".into(),
            Some(None) => "On".into(),
            Some(Some(1)) => "On, 1 device".into(),
            Some(Some(count)) => format!("On, {count} devices"),
        };
        let on = self.state.hotspot.is_some();
        let mut form = column![
            row![
                column![text("Wi-Fi hotspot"), text(state).size(12).color(DIM)].spacing(3),
                horizontal_space(),
                toggler(on)
                    .on_toggle_maybe(self.state.busy.is_empty().then_some(Message::Hotspot))
                    .style(switch)
            ]
            .align_y(Center)
        ]
        .spacing(12);
        if cfg!(target_os = "macos") {
            form = form.push(
                text("macOS keeps this switch to itself. It opens Internet Sharing for you.")
                    .size(12)
                    .color(DIM),
            );
        } else {
            form = form
                .push(self.field(Field::Ssid, "Name", &self.ssid, !on))
                .push(self.field(Field::Password, "Password", &self.password, !on));
        }
        column![card(form)]
    }

    fn input<'a>(
        &self,
        field: Field,
        hint: &str,
        value: &str,
    ) -> text_input::TextInput<'a, Message> {
        text_input(hint, value)
            .padding(8)
            .style(input_style)
            .on_input(move |value| Message::Edit(field, value))
    }

    fn field<'a>(
        &self,
        field: Field,
        label: &'a str,
        value: &'a str,
        active: bool,
    ) -> Element<'a, Message> {
        let input = text_input(label, value)
            .secure(matches!(field, Field::Pin | Field::Password))
            .padding(8)
            .style(input_style);
        row![
            text(label).width(70),
            if active {
                input.on_input(move |value| Message::Edit(field, value))
            } else {
                input
            }
        ]
        .align_y(Center)
        .into()
    }

    /// A button that waits while the engine works.
    fn action(&self, label: &'static str, message: Option<Message>) -> Element<'_, Message> {
        button(text(label))
            .padding([8, 12])
            .style(|_, status| solid(status))
            .on_press_maybe(message.filter(|_| self.state.busy.is_empty()))
            .into()
    }

    fn data(&self) -> Column<'_, Message> {
        let state = &self.state;
        let limit = u64::from(state.config.limit) * 1_000_000_000;
        let used = bytes(state.period);
        let mut plan = column![row![
            text("This plan period"),
            horizontal_space(),
            text(if limit == 0 {
                used
            } else {
                format!("{used} of {}", bytes(limit))
            })
        ]]
        .spacing(10);
        if let Some(percent) = state.period.saturating_mul(100).checked_div(limit) {
            let percent = percent.min(100) as u16;
            let color = if percent >= 80 { RED } else { TEXT };
            let part = |portion, color| {
                container(Space::new(Fill, 5))
                    .width(FillPortion(portion))
                    .style(move |_| container::background(color))
            };
            let mut bar = row![];
            if percent > 0 {
                bar = bar.push(part(percent, color));
            }
            if percent < 100 {
                bar = bar.push(part(100 - percent, LINE));
            }
            plan = plan.push(bar);
        }
        let changed = self.limit.trim().parse().unwrap_or(0) != state.config.limit
            || self.plan_text() != state.config.plan.to_string();
        let choice = |label, days: bool| {
            button(text(label))
                .padding([7, 10])
                .style(move |_, status| flat(self.by_days == days, status))
                .on_press(Message::ByDays(days))
        };
        let period = if self.by_days {
            row![
                text("Lasts"),
                self.input(Field::PlanDays, "30", &self.plan_days).width(45),
                text("days, from"),
                self.input(Field::PlanStart, "2026-12-05", &self.plan_start)
                    .width(95),
            ]
        } else {
            row![
                text("Resets on day"),
                self.input(Field::ResetDay, "1", &self.reset_day).width(45),
            ]
        };
        plan = plan
            .push(
                row![
                    text("Limit"),
                    self.input(Field::Limit, "none", &self.limit).width(60),
                    text("GB"),
                    horizontal_space(),
                    choice("Monthly", false),
                    choice("By days", true),
                ]
                .spacing(8)
                .align_y(Center),
            )
            .push(
                row![
                    period.spacing(8).align_y(Center),
                    horizontal_space(),
                    self.action("Save", changed.then_some(Message::SavePlan))
                ]
                .align_y(Center),
            );
        let carrier = column![
            row![
                text("Ask the carrier"),
                horizontal_space(),
                self.input(Field::Code, "*100#", &self.code).width(90),
                self.action(
                    "Ask",
                    self.sim_ready()
                        .then(|| Message::Send(Command::Ussd(self.code.trim().into())))
                )
            ]
            .spacing(8)
            .align_y(Center),
            plain(if state.reply.is_empty() {
                "Shows how much is left on the card".into()
            } else {
                state.reply.clone()
            })
            .size(12)
            .color(if state.reply.is_empty() { DIM } else { TEXT }),
            row![
                text("Correct the used data"),
                horizontal_space(),
                self.input(Field::Used, "12.5", &self.used).width(60),
                text("GB"),
                self.action("Set", (!self.used.is_empty()).then_some(Message::SetUsed)),
            ]
            .spacing(8)
            .align_y(Center),
        ]
        .spacing(10);
        let today = state.days.last().copied().unwrap_or(0);
        let chart = |title, value: String, bars| {
            card(
                column![
                    row![
                        text(title).size(12).color(DIM),
                        horizontal_space(),
                        text(value).size(12)
                    ],
                    bars
                ]
                .spacing(8),
            )
        };
        let (down, up) = state.speed;
        // Fill the left side, so new points always enter on the right.
        let empty = SPEED_POINTS - self.speeds.len();
        let speeds = std::iter::repeat_n(0, empty).chain(self.speeds.iter().copied());
        column![
            card(plan),
            card(carrier),
            chart(
                "Last 30 days",
                format!("Today {}", bytes(today)),
                bars(state.days.iter().copied(), 3)
            ),
            chart(
                "Speed, last 2 minutes",
                format!("{}/s", bytes(down + up)),
                bars(speeds, 1)
            ),
        ]
    }

    fn settings(&self) -> Column<'_, Message> {
        let folder = config::dir().map_or("No home folder".into(), |dir| dir.display().to_string());
        column![
            card(option(
                "Start at login",
                "Starts hidden in the tray",
                self.startup,
                Message::Startup
            )),
            card(option(
                "Keep running in the tray",
                "Off means closing the window quits and disconnects 4G",
                self.state.config.tray,
                |on| Message::Send(Command::Tray(on))
            )),
            card(
                row![
                    column![text("Data folder"), text(folder).size(12).color(DIM)]
                        .spacing(3)
                        .width(Fill),
                    self.action("Change", Some(Message::PickFolder))
                ]
                .spacing(10)
                .align_y(Center)
            ),
        ]
    }

    fn messages(&self) -> Column<'_, Message> {
        let state = &self.state;
        let parts = match pdu::count(&self.text) {
            _ if self.text.is_empty() => String::new(),
            1 => "1 SMS".into(),
            parts => format!("{parts} SMS"),
        };
        let ready =
            self.sim_ready() && !self.sending && !self.to.is_empty() && !self.text.is_empty();
        let mut page = column![card(
            column![
                self.input(Field::To, "Phone number", &self.to),
                self.input(Field::Text, "Message", &self.text),
                row![
                    text(parts).size(12).color(DIM),
                    horizontal_space(),
                    self.action(
                        "Send",
                        ready.then(|| {
                            Message::Send(Command::SendSms(self.to.clone(), self.text.clone()))
                        })
                    )
                ]
                .align_y(Center)
            ]
            .spacing(8)
        )];
        let empty = match &state.sms {
            None if self.sim_ready() => "Reading messages",
            None => "Messages need a working SIM card",
            Some(list) if list.is_empty() => "No messages",
            Some(_) => "",
        };
        if !empty.is_empty() {
            page = page.push(card(text(empty).color(DIM)));
        }
        for sms in state.sms.iter().flatten() {
            let small = |label, message| {
                button(text(label).size(12))
                    .padding([4, 8])
                    .style(|_, status| flat(false, status))
                    .on_press(message)
            };
            let buttons = if self.delete.as_ref() == Some(&sms.places) {
                row![
                    small(
                        "Delete for good",
                        Message::Send(Command::DeleteSms(sms.places.clone()))
                    ),
                    small("Keep", Message::Delete(None)),
                ]
            } else {
                row![
                    small("Reply", Message::Reply(sms.from.clone())),
                    small("Delete", Message::Delete(Some(sms.places.clone()))),
                ]
            };
            page = page.push(card(
                column![
                    row![
                        plain(sms.from.clone()),
                        text(&sms.date).size(12).color(DIM),
                        horizontal_space(),
                        buttons
                    ]
                    .spacing(8)
                    .align_y(Center),
                    plain(sms.text.clone())
                ]
                .spacing(4),
            ));
        }
        page
    }

    fn calls(&self) -> Column<'_, Message> {
        let state = &self.state;
        let top = if let Some(call) = &state.call {
            let status = match call.state {
                CallState::Incoming => "Incoming call",
                CallState::Dialing => "Calling",
                CallState::Ringing => "Ringing",
                CallState::Active => "In a call",
            };
            let mut buttons = row![].spacing(8);
            if call.state == CallState::Incoming {
                buttons = buttons.push(self.action("Answer", Some(Message::Send(Command::Answer))));
            } else {
                buttons = buttons.push(self.action(
                    if state.muted { "Unmute" } else { "Mute" },
                    Some(Message::Send(Command::Mute(!state.muted))),
                ));
            }
            buttons = buttons.push(self.action("Hang up", Some(Message::Send(Command::HangUp))));
            row![
                column![
                    text(&call.number).size(20),
                    text(status).size(12).color(DIM)
                ]
                .spacing(3),
                horizontal_space(),
                buttons
            ]
        } else {
            row![
                self.input(Field::Number, "Phone number", &self.number),
                self.action(
                    "Call",
                    (self.sim_ready() && !self.number.is_empty())
                        .then(|| Message::Send(Command::Dial(self.number.clone())))
                )
            ]
            .spacing(8)
        };
        let keys =
            ["123", "456", "789", "*0#"]
                .into_iter()
                .fold(column![].spacing(4), |rows, keys| {
                    rows.push(keys.chars().fold(row![].spacing(4), |row, key| {
                        row.push(
                            button(text(key).size(16).width(Fill).center())
                                .width(Fill)
                                .padding(8)
                                .style(|_, status| flat(status != button::Status::Hovered, status))
                                .on_press(Message::Key(key)),
                        )
                    }))
                });
        let hint = if !cfg!(feature = "calls") {
            "This build has no call sound"
        } else if self.sim_ready() {
            "Uses the default microphone and speakers of this computer"
        } else {
            "Calls need a working SIM card"
        };
        column![
            card(top.align_y(Center)),
            card(keys),
            card(text(hint).size(12).color(DIM))
        ]
    }

    fn gps(&self) -> Column<'_, Message> {
        let state = &self.state;
        let mut page = column![card(option(
            "GPS",
            "Works without a SIM card. Needs a separate GPS antenna (not the 4G one) and open sky.",
            state.gps.is_some(),
            |on| Message::Send(Command::Gps(on))
        ))];
        match &state.gps {
            None => {}
            Some(None) => {
                page = page.push(card(
                    column![
                        text("Looking for satellites"),
                        text("The first position takes about a minute")
                            .size(12)
                            .color(DIM)
                    ]
                    .spacing(3),
                ));
            }
            Some(Some(position)) => {
                page = page
                    .push(card(
                        row![
                            column![
                                text(position.to_string()).size(18),
                                text(&position.time).size(12).color(DIM)
                            ]
                            .spacing(3),
                            horizontal_space(),
                            self.action("Copy", Some(Message::Copy(position.to_string())))
                        ]
                        .align_y(Center),
                    ))
                    .push(card(
                        row![
                            figure("Altitude", format!("{:.0} m", position.altitude)),
                            figure("Speed", format!("{:.0} km/h", position.speed)),
                        ]
                        .spacing(10),
                    ));
            }
        }
        page
    }

    fn network(&self) -> Column<'_, Message> {
        let state = &self.state;
        let modem = state.modem.as_ref();
        let mut sim = column![
            row![
                self.field(Field::Apn, "APN", &self.apn, true),
                self.action(
                    "Save",
                    (self.apn.trim() != state.config.apn).then_some(Message::SaveApn)
                )
            ]
            .spacing(8)
        ]
        .spacing(10);
        if modem.is_some_and(|modem| modem.sim == "SIM PIN") {
            sim = sim.push(
                row![
                    self.field(Field::Pin, "PIN", &self.pin, true),
                    self.action("Unlock", (!self.pin.is_empty()).then_some(Message::Unlock))
                ]
                .spacing(8),
            );
        }
        let networks = Network::ALL
            .into_iter()
            .fold(row![].spacing(4), |row, mode| {
                let selected = modem.and_then(|modem| modem.network) == Some(mode);
                row.push(
                    button(text(mode.label()))
                        .padding([7, 12])
                        .style(move |_, status| flat(selected, status))
                        .on_press_maybe(
                            (state.busy.is_empty() && modem.is_some())
                                .then_some(Message::Send(Command::Network(mode))),
                        ),
                )
            });
        sim = sim
            .push(row![text("Network").width(70), networks].align_y(Center))
            .push(
                text("Auto uses 4G and falls back to 3G, then 2G")
                    .size(12)
                    .color(DIM),
            );
        column![card(sim)]
    }

    fn usb(&self) -> Column<'_, Message> {
        let state = &self.state;
        let current = state.usb_mode.map_or("Not connected".into(), |mode| {
            format!("{} ({mode:04x})", modem::mode_name(mode))
        });
        let mut manual = column![row![
            text("Current mode"),
            horizontal_space(),
            text(current).color(DIM)
        ]]
        .spacing(10);
        if let Some(mode) = self.usb_mode {
            manual = manual
                .push(
                    text(format!(
                        "Switch to {}? The modem remembers this and restarts.",
                        modem::mode_name(mode)
                    ))
                    .size(12),
                )
                .push(
                    row![
                        self.action("Switch", Some(Message::Send(Command::UsbMode(mode)))),
                        self.action("Cancel", Some(Message::UsbMode(None)))
                    ]
                    .spacing(8),
                );
        } else if let Some(mode) = state.usb_mode.filter(|_| !state.config.auto_usb) {
            let offer = |label, target: u16| {
                self.action(
                    label,
                    (mode != target).then_some(Message::UsbMode(Some(target))),
                )
            };
            manual = manual.push(
                row![
                    offer("Use as network card", modem::NETWORK_CARD),
                    offer("Back to QMI", modem::QMI)
                ]
                .spacing(8),
            );
        }
        column![
            card(option(
                "Switch automatically",
                "Network card while this runs, the old mode after you quit",
                state.config.auto_usb,
                |on| Message::Send(Command::AutoUsb(on))
            )),
            card(manual)
        ]
    }
}

/// Text from outside. Other scripts and emoji need the slower font lookup.
fn plain<'a>(content: String) -> iced::widget::Text<'a> {
    text(content).shaping(text::Shaping::Advanced)
}

fn option<'a>(
    title: &'a str,
    detail: &'a str,
    on: bool,
    message: impl Fn(bool) -> Message + 'a,
) -> Element<'a, Message> {
    row![
        column![text(title), text(detail).size(12).color(DIM)]
            .spacing(3)
            .width(Fill),
        toggler(on).on_toggle(message).style(switch)
    ]
    .spacing(10)
    .align_y(Center)
    .into()
}

const CHART_HEIGHT: u16 = 48;
const SPEED_POINTS: usize = 60;

fn bars<'a>(values: impl Iterator<Item = u64> + Clone, gap: u16) -> Element<'a, Message> {
    let top = values.clone().max().unwrap_or(0).max(1);
    values
        .fold(row![].spacing(gap).height(CHART_HEIGHT), |row, value| {
            let height = (value as f64 / top as f64 * f64::from(CHART_HEIGHT)) as u16;
            let color = if value > 0 { TEXT } else { LINE };
            row.push(
                container(Space::new(Fill, height.max(1)))
                    .width(Fill)
                    .style(move |_| container::background(color)),
            )
        })
        .align_y(iced::Alignment::End)
        .into()
}

const TEXT: Color = Color::from_rgb(0.95, 0.95, 0.95);
const DIM: Color = Color::from_rgb(0.62, 0.62, 0.62);
const LINE: Color = Color::from_rgb(0.29, 0.29, 0.29);
const SIDE: Color = Color::from_rgb(0.13, 0.13, 0.13);
const CARD: Color = Color::from_rgb(0.175, 0.175, 0.175);
const BACKGROUND: Color = Color::from_rgb(0.153, 0.153, 0.153);
const DARK: Color = Color::from_rgb(0.12, 0.12, 0.12);
const RED: Color = Color::from_rgb(0.88, 0.44, 0.35);

fn theme() -> Theme {
    Theme::custom(
        "Graphite".into(),
        iced::theme::Palette {
            background: BACKGROUND,
            text: TEXT,
            primary: TEXT,
            success: TEXT,
            danger: RED,
        },
    )
}

fn card<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .padding([11, 14])
        .width(Fill)
        .style(|_| {
            container::Style::from(CARD)
                .border(iced::Border::default().rounded(8).width(1).color(LINE))
        })
        .into()
}

/// What happens next, in one sentence.
fn plan(state: &Snapshot) -> String {
    let primary = state.primary.as_deref().unwrap_or("another network");
    let problem = state.modem.as_ref().and_then(modem::Status::problem);
    if state.manual {
        "4G stays on until you press Disconnect".into()
    } else if !state.config.failover {
        "Off, 4G connects only when you press the button".into()
    } else if state.usb_mode.is_none() {
        "Starts working when you connect the modem".into()
    } else if state.paused {
        "Paused until your internet returns".into()
    } else if state.lte {
        format!("Goes back when {primary} works again")
    } else if let Some(problem) = problem {
        format!("Cannot take over: {problem}")
    } else if state.primary.is_some() {
        format!("Ready, switches to 4G when {primary} stops working")
    } else {
        "No other network, connecting over 4G".into()
    }
}

fn figure<'a>(label: &'a str, value: String) -> Element<'a, Message> {
    column![text(label).size(12).color(DIM), text(value).size(15)]
        .spacing(3)
        .width(FillPortion(1))
        .into()
}

fn flat(selected: bool, status: button::Status) -> button::Style {
    let background = match status {
        _ if selected => Some(LINE.into()),
        button::Status::Hovered => Some(CARD.into()),
        _ => None,
    };
    button::Style {
        background,
        text_color: if selected { TEXT } else { DIM },
        border: iced::Border::default().rounded(6),
        ..Default::default()
    }
}

fn solid(status: button::Status) -> button::Style {
    let (background, text_color) = match status {
        button::Status::Disabled => (LINE, DIM),
        button::Status::Hovered => (Color::WHITE, DARK),
        _ => (Color::from_rgb(0.87, 0.87, 0.87), DARK),
    };
    button::Style {
        background: Some(background.into()),
        text_color,
        border: iced::Border::default().rounded(6),
        ..Default::default()
    }
}

fn switch(_: &Theme, status: toggler::Status) -> toggler::Style {
    let on = matches!(
        status,
        toggler::Status::Active { is_toggled: true }
            | toggler::Status::Hovered { is_toggled: true }
    );
    toggler::Style {
        background: if on { TEXT } else { LINE },
        background_border_width: 0.,
        background_border_color: Color::TRANSPARENT,
        foreground: if on { DARK } else { DIM },
        foreground_border_width: 0.,
        foreground_border_color: Color::TRANSPARENT,
    }
}

fn input_style(theme: &Theme, status: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: DARK.into(),
        border: iced::Border::default().rounded(6).width(1).color(LINE),
        ..text_input::default(theme, status)
    }
}

fn bytes(value: u64) -> String {
    match value {
        0..1_000 => format!("{value} B"),
        1_000..1_000_000 => format!("{:.0} kB", value as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", value as f64 / 1e6),
        _ => format!("{:.2} GB", value as f64 / 1e9),
    }
}

#[test]
fn the_plan_follows_the_state() {
    let mut state = Snapshot {
        primary: Some("Wi-Fi".into()),
        usb_mode: Some(modem::RNDIS),
        ..Default::default()
    };
    assert_eq!(
        plan(&state),
        "Ready, switches to 4G when Wi-Fi stops working"
    );
    state.lte = true;
    assert_eq!(plan(&state), "Goes back when Wi-Fi works again");
    state.manual = true;
    assert!(plan(&state).contains("until you press Disconnect"));
}

#[test]
fn sizes_are_short() {
    assert_eq!(bytes(0), "0 B");
    assert_eq!(bytes(1_500_000), "1.5 MB");
    assert_eq!(bytes(2_340_000_000), "2.34 GB");
}
