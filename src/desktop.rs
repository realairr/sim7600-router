use super::{Route, route};
use iced::{
    Color, Element,
    Length::{Fill, FillPortion},
    Point, Rectangle, Renderer, Size, Theme, mouse,
    widget::{
        Column, button, canvas, column, container, horizontal_space, progress_bar, row, scrollable,
        text, text_input, toggler, vertical_space,
    },
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub fn run() -> iced::Result {
    iced::application("SIM7600 Router   /   Preview", Panel::update, Panel::view)
        .settings(iced::Settings {
            default_text_size: iced::Pixels(14.),
            ..Default::default()
        })
        .window(iced::window::Settings {
            size: Size::new(740., 510.),
            min_size: Some(Size::new(640., 440.)),
            ..Default::default()
        })
        .theme(|panel| panel.theme.clone())
        .subscription(|panel| {
            if panel.link() == Route::Mobile || panel.samples.iter().any(|&v| v != (0., 0.)) {
                iced::time::every(Duration::from_secs(1)).map(|_| Msg::Tick)
            } else {
                iced::Subscription::none()
            }
        })
        .run()
}
type View<'a> = Element<'a, Msg>;
const PAGES: [&str; 8] = [
    "Overview",
    "Traffic",
    "Data usage",
    "SIM & network",
    "Messages",
    "Hotspot",
    "Failover",
    "Diagnostics",
];
#[derive(Clone, Debug)]
enum Msg {
    Scan,
    Ports(Result<Vec<String>, String>),
    Page(usize),
    Tick,
    Theme,
    Outage,
    Auto(bool),
    Sim(bool),
    Remote(bool),
    Hotspot(bool),
    Edit(usize, String),
    PreviewSms,
    Clear,
}
const HOST: usize = 0;
const APN: usize = 1;
const LIMIT: usize = 2;
const PHONE: usize = 3;
const BODY: usize = 4;
const SSID: usize = 5;
const PIN: usize = 6;
const PASSWORD: usize = 7;
struct Panel {
    ports: String,
    scanning: bool,
    page: usize,
    theme: Theme,
    online: bool,
    auto: bool,
    sim: bool,
    remote: bool,
    hotspot: bool,
    fields: [String; 8],
    samples: VecDeque<(f32, f32)>,
    started: Instant,
    used: f64,
    messages: VecDeque<String>,
    events: VecDeque<String>,
}
impl Default for Panel {
    fn default() -> Self {
        Self {
            ports: "".into(),
            scanning: false,
            page: 0,
            theme: graphite(false),
            online: true,
            auto: true,
            sim: true,
            remote: false,
            hotspot: false,
            fields: ["", "internet", "10", "", "", "SIM7600", "", ""].map(String::from),
            samples: VecDeque::from(vec![(0., 0.); 60]),
            started: Instant::now(),
            used: 0.,
            messages: VecDeque::new(),
            events: VecDeque::from(["00:00   Preview started".into()]),
        }
    }
}
impl Panel {
    fn link(&self) -> Route {
        route(self.online, self.auto, self.sim)
    }
    fn update(&mut self, msg: Msg) -> iced::Task<Msg> {
        let before = self.link();
        match msg {
            Msg::Scan => {
                self.scanning = true;
                return iced::Task::perform(async { crate::modem::ports() }, Msg::Ports);
            }
            Msg::Ports(result) => {
                self.scanning = false;
                self.ports = match result {
                    Ok(list) if list.is_empty() => "No serial ports detected".into(),
                    Ok(list) => list.join("\n"),
                    Err(e) => e,
                };
            }

            Msg::Page(i) => self.page = i,
            Msg::Theme => self.theme = graphite(!self.light()),
            Msg::Remote(v) => self.remote = v,
            Msg::Sim(v) => self.sim = v,
            Msg::Auto(v) => self.auto = v,
            Msg::Hotspot(v) => self.hotspot = v,
            Msg::Outage => self.online = !self.online,
            Msg::Edit(i, s) => self.fields[i] = s,
            Msg::Clear => self.events.clear(),
            Msg::PreviewSms => {
                self.messages.push_front(format!(
                    "{}    /    {}",
                    self.fields[PHONE], self.fields[BODY]
                ));
                self.messages.truncate(20);
                self.fields[BODY].clear();
            }
            Msg::Tick => {
                let t = self.started.elapsed().as_secs_f32();
                let speeds = if self.link() == Route::Mobile {
                    (
                        14. + 6. * (t * 0.4).sin() + 3. * (t * 1.72).sin(),
                        3. + 2. * (t * 0.72).cos(),
                    )
                } else {
                    (0., 0.)
                };
                self.used += f64::from(speeds.0 + speeds.1) / 8.;
                self.samples.pop_front();
                self.samples.push_back(speeds);
            }
        }
        if self.link() != before {
            self.events.push_front(format!(
                "{:02}:{:02}   {}",
                self.started.elapsed().as_secs() / 60,
                self.started.elapsed().as_secs() % 60,
                self.status()
            ));
            self.events.truncate(50);
        }
        iced::Task::none()
    }
    fn status(&self) -> &'static str {
        match self.link() {
            Route::Primary => "Primary online",
            Route::Mobile => "LTE backup active",
            Route::Offline => "No connection",
        }
    }
    fn light(&self) -> bool {
        !self.theme.extended_palette().is_dark
    }
    fn accent(&self) -> Color {
        self.theme.palette().primary
    }
    fn field(&self, id: usize, label: &'static str) -> View<'_> {
        column![
            text(label).size(12),
            text_input(label, &self.fields[id])
                .on_input(move |s| Msg::Edit(id, s))
                .secure(matches!(id, PIN | PASSWORD))
                .padding(8)
        ]
        .spacing(4)
        .into()
    }
    fn test(&self) -> View<'_> {
        button(if self.online {
            "Simulate outage"
        } else {
            "Restore primary"
        })
        .padding([7, 11])
        .on_press(Msg::Outage)
        .into()
    }
    fn traffic(&self) -> View<'_> {
        let (down, up) = self.samples.back().copied().unwrap_or_default();
        card(
            column![
                row![
                    text("LTE traffic").size(15),
                    horizontal_space(),
                    text("Last 60 seconds").size(12)
                ],
                row![
                    text(format!("Download   {down:.1} Mbps")).color(self.accent()),
                    text(format!("Upload   {up:.1} Mbps")).color(upload_color(&self.theme))
                ]
                .spacing(17),
                canvas(Plot(&self.samples, self.accent()))
                    .width(Fill)
                    .height(82),
                row![
                    text("60s ago").size(11),
                    horizontal_space(),
                    text("Now").size(11)
                ]
            ]
            .spacing(8),
        )
    }
    fn usage(&self) -> View<'_> {
        let cap = self.fields[LIMIT]
            .parse::<f64>()
            .ok()
            .filter(|x| x.is_finite() && *x > 0.);
        let ratio = cap.map(|x| self.used / 1000. / x).unwrap_or_default();
        card(
            column![
                text("Session data").size(14),
                text(format!("{:.1} MB", self.used)).size(20),
                progress_bar(0.0..=1., ratio.min(1.) as f32)
                    .height(6)
                    .style(|theme: &Theme| progress_bar::Style {
                        background: gray(if theme.extended_palette().is_dark {
                            65
                        } else {
                            225
                        })
                        .into(),
                        bar: theme.palette().primary.into(),
                        border: iced::Border::default().rounded(3)
                    }),
                text(match cap {
                    Some(v) => format!("{:.1}% of {v} GB   /   Display only", ratio * 100.),
                    None => "Enter a positive limit in GB".into(),
                })
                .size(12)
            ]
            .spacing(10),
        )
    }
    fn overview(&self) -> Column<'_, Msg> {
        let state = if !self.sim {
            "No SIM"
        } else if self.link() == Route::Mobile {
            "Connected"
        } else if self.auto {
            "Standby"
        } else {
            "Disabled"
        };
        column![
            card(
                column![
                    row![
                        column![text(self.status()).size(20).color(
                            if self.link() == Route::Offline {
                                Color::from_rgb8(224, 112, 89)
                            } else {
                                self.accent()
                            }
                        )]
                        .spacing(4),
                        horizontal_space(),
                        self.test()
                    ]
                    .align_y(iced::Alignment::Center),
                    row![
                        text(format!("LTE   /   {state}")),
                        horizontal_space(),
                        text(if self.auto {
                            "Automatic fallback"
                        } else {
                            "Fallback off"
                        })
                    ]
                ]
                .spacing(12)
            ),
            self.traffic(),
            row![
                container(self.usage()).width(FillPortion(1)),
                container(card(
                    column![
                        text("SIM7600G-H").size(14),
                        text(if self.sim {
                            "LTE   /   Band 3"
                        } else {
                            "SIM missing"
                        })
                        .size(18),
                        text(if self.sim {
                            "Demo carrier     -87 dBm"
                        } else {
                            "No signal data"
                        }),
                        button("Network details")
                            .padding(0)
                            .style(button::text)
                            .on_press(Msg::Page(3))
                    ]
                    .spacing(5)
                ))
                .width(FillPortion(1))
            ]
            .spacing(9)
        ]
        .spacing(9)
    }
    fn hotspot_status(&self) -> &'static str {
        if !self.hotspot {
            "Hotspot off"
        } else if self.fields[SSID].trim().is_empty() || self.fields[PASSWORD].len() < 8 {
            "Enter a name and at least 8 password characters"
        } else if self.link() != Route::Mobile {
            "Waiting for LTE"
        } else {
            "Simulated hotspot active"
        }
    }
    fn content(&self) -> Column<'_, Msg> {
        match self.page {
            0 => self.overview(),
            1 => column![self.traffic(), self.test()].spacing(12),
            2 => column![self.usage(), self.field(LIMIT, "Session limit (GB)")].spacing(13),
            3 => column![
                card(
                    column![
                        text("Modem source").size(16),
                        toggler(self.remote)
                            .label("Remote server")
                            .on_toggle(Msg::Remote),
                        if self.remote {
                            self.field(HOST, "Server address (preview only)")
                        } else {
                            text("Local USB   /   SIM7600G-H").into()
                        }
                    ]
                    .spacing(10)
                ),
                card(
                    column![
                        toggler(self.sim)
                            .label("Simulate SIM present")
                            .on_toggle(Msg::Sim),
                        text(if self.sim {
                            "Demo carrier   /   LTE B3   /   -87 dBm"
                        } else {
                            "No SIM detected"
                        }),
                        self.field(APN, "Access point (APN)"),
                        self.field(PIN, "SIM PIN (dummy values only)")
                    ]
                    .spacing(10)
                )
            ]
            .spacing(10),
            4 => {
                let can_preview =
                    !self.fields[PHONE].trim().is_empty() && !self.fields[BODY].trim().is_empty();
                let mut body = column![
                    self.field(PHONE, "Demo recipient"),
                    self.field(BODY, "Message"),
                    button("Add local preview")
                        .padding(10)
                        .on_press_maybe(can_preview.then_some(Msg::PreviewSms)),
                    text("Outbox previews").size(16)
                ]
                .spacing(10);
                for s in &self.messages {
                    body = body.push(card(column![text(s.as_str())]));
                }
                body.push(text("Inbox   /   No incoming messages"))
            }
            5 => column![card(
                column![
                    toggler(self.hotspot)
                        .label("Share LTE over Wi-Fi")
                        .on_toggle(Msg::Hotspot),
                    self.field(SSID, "Network name"),
                    self.field(PASSWORD, "Wi-Fi password (dummy values only)"),
                    text(self.hotspot_status())
                ]
                .spacing(12)
            )],
            6 => column![card(
                column![
                    toggler(self.auto)
                        .label("Automatic LTE fallback")
                        .on_toggle(Msg::Auto),
                    text("Return to the primary link as soon as it recovers."),
                    text(self.status()).size(18),
                    self.test(),
                    toggler(self.sim)
                        .label("Simulate SIM present")
                        .on_toggle(Msg::Sim)
                ]
                .spacing(13)
            )],
            _ => {
                let mut log = column![
                    text("Simulated route history").size(15),
                    button("Clear history").on_press(Msg::Clear)
                ]
                .spacing(9);
                for e in &self.events {
                    log = log.push(text(e.as_str()));
                }
                column![
                    card(
                        column![
                            row![
                                text("Local serial ports").size(16),
                                horizontal_space(),
                                button("Scan ports")
                                    .on_press_maybe((!self.scanning).then_some(Msg::Scan))
                            ]
                            .align_y(iced::Alignment::Center),
                            text(if self.scanning {
                                "Scanning..."
                            } else {
                                self.ports.as_str()
                            })
                        ]
                        .spacing(8)
                    ),
                    card(log)
                ]
                .spacing(10)
            }
        }
    }
    fn view(&self) -> View<'_> {
        let mut nav = Column::new();
        for (i, label) in PAGES.iter().enumerate() {
            let selected = self.page == i;
            nav = nav.push(
                button(text(*label).size(14))
                    .width(Fill)
                    .padding([10, 14])
                    .style(move |theme, status| nav_style(theme, status, selected))
                    .on_press(Msg::Page(i)),
            );
        }
        nav = nav.push(vertical_space()).push(
            button(if self.light() {
                "Dark mode"
            } else {
                "Light mode"
            })
            .style(|theme, status| nav_style(theme, status, false))
            .padding([10, 14])
            .width(Fill)
            .on_press(Msg::Theme),
        );
        let header = row![
            text(PAGES[self.page]).size(22),
            horizontal_space(),
            text(if self.page == 7 {
                "Local diagnostics"
            } else if self.remote {
                "Simulation   /   Remote"
            } else {
                "Simulation   /   USB"
            })
            .color(self.accent())
        ]
        .align_y(iced::Alignment::Center);
        row![
            container(nav)
                .width(148)
                .height(Fill)
                .style(|theme| container::background(sidebar(theme))),
            container(
                column![
                    header,
                    scrollable(
                        container(self.content())
                            .width(Fill)
                            .padding(iced::Padding::default().right(8))
                    )
                    .height(Fill)
                ]
                .spacing(10)
            )
            .padding(15)
            .width(Fill)
        ]
        .into()
    }
}
fn gray(value: u8) -> Color {
    Color::from_rgb8(value, value, value)
}

fn graphite(light: bool) -> Theme {
    Theme::custom(
        if light { "Paper" } else { "Graphite" }.into(),
        iced::theme::Palette {
            background: gray(if light { 248 } else { 39 }),
            text: gray(if light { 32 } else { 247 }),
            primary: gray(if light { 53 } else { 232 }),
            success: gray(if light { 70 } else { 210 }),
            danger: Color::from_rgb8(210, 90, 75),
        },
    )
}
fn upload_color(theme: &Theme) -> Color {
    gray(if theme.extended_palette().is_dark {
        158
    } else {
        120
    })
}
fn sidebar(theme: &Theme) -> Color {
    gray(if theme.extended_palette().is_dark {
        33
    } else {
        234
    })
}
fn nav_style(theme: &Theme, status: button::Status, selected: bool) -> button::Style {
    let palette = theme.palette();
    let fill = match status {
        button::Status::Hovered | button::Status::Pressed => {
            gray(if theme.extended_palette().is_dark {
                50
            } else {
                222
            })
        }
        _ if selected => palette.background,
        _ => sidebar(theme),
    };
    button::Style {
        background: Some(fill.into()),
        text_color: palette.text,
        ..Default::default()
    }
}
fn card(body: Column<'_, Msg>) -> View<'_> {
    container(body)
        .style(|theme: &Theme| {
            let dark = theme.extended_palette().is_dark;
            container::Style {
                background: Some(gray(if dark { 44 } else { 255 }).into()),
                border: iced::Border::default()
                    .rounded(8)
                    .width(1)
                    .color(gray(if dark { 73 } else { 211 })),
                ..Default::default()
            }
        })
        .width(Fill)
        .padding(12)
        .into()
}
struct Plot<'a>(&'a VecDeque<(f32, f32)>, Color);
impl canvas::Program<Msg> for Plot<'_> {
    type State = ();
    fn draw(
        &self,
        _: &(),
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        for i in 0..=4 {
            let y = bounds.height * i as f32 / 4.;
            frame.stroke(
                &canvas::Path::line(Point::new(0., y), Point::new(bounds.width, y)),
                canvas::Stroke::default().with_color(theme.palette().text.scale_alpha(0.13)),
            );
        }
        for (download, color) in [(true, self.1), (false, upload_color(theme))] {
            let path = canvas::Path::new(|p| {
                for (i, &(down, up)) in self.0.iter().enumerate() {
                    let speed = if download { down } else { up };
                    let point = Point::new(
                        i as f32 * bounds.width / 59.,
                        (bounds.height - 2.) * (1. - speed / 25.),
                    );
                    if i == 0 {
                        p.move_to(point)
                    } else {
                        p.line_to(point)
                    }
                }
            });
            frame.stroke(
                &path,
                canvas::Stroke::default().with_width(2.).with_color(color),
            );
        }
        vec![frame.into_geometry()]
    }
}
#[test]
fn usage_only_increases_during_fallback() {
    let mut panel = Panel::default();
    let _ = panel.update(Msg::Tick);
    assert_eq!(panel.used, 0.);
    let _ = panel.update(Msg::Outage);
    let _ = panel.update(Msg::Tick);
    let used = panel.used;
    assert!(used > 0.);
    let _ = panel.update(Msg::Outage);
    let _ = panel.update(Msg::Tick);
    assert_eq!(panel.used, used);
    assert_eq!(panel.samples.back(), Some(&(0., 0.)));
    for i in 0..PAGES.len() {
        let _ = panel.update(Msg::Page(i));
        let _ = panel.view();
    }
}
