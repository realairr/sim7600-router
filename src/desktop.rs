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
use std::{collections::VecDeque, time::Duration};

pub fn run() -> iced::Result {
    iced::application("SIM7600 Router   /   Preview", Panel::update, Panel::view)
        .window(iced::window::Settings {
            size: Size::new(1080., 740.),
            min_size: Some(Size::new(870., 600.)),
            ..Default::default()
        })
        .theme(|p| {
            if p.light {
                Theme::Light
            } else {
                Theme::TokyoNight
            }
        })
        .subscription(|_| iced::time::every(Duration::from_secs(1)).map(|_| Msg::Tick))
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
    page: usize,
    light: bool,
    online: bool,
    auto: bool,
    sim: bool,
    remote: bool,
    hotspot: bool,
    fields: [String; 8],
    samples: VecDeque<(f32, f32)>,
    seconds: u64,
    used: f64,
    messages: VecDeque<String>,
    events: VecDeque<String>,
}
impl Default for Panel {
    fn default() -> Self {
        Self {
            page: 0,
            light: false,
            online: true,
            auto: true,
            sim: true,
            remote: false,
            hotspot: false,
            fields: ["", "internet", "10", "", "", "SIM7600", "", ""].map(String::from),
            samples: VecDeque::from(vec![(0., 0.); 60]),
            seconds: 0,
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
    fn update(&mut self, msg: Msg) {
        let before = self.link();
        match msg {
            Msg::Page(i) => self.page = i,
            Msg::Theme => self.light = !self.light,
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
                self.seconds += 1;
                let t = self.seconds as f32;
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
                self.seconds / 60,
                self.seconds % 60,
                self.status()
            ));
            self.events.truncate(50);
        }
    }
    fn status(&self) -> &'static str {
        match self.link() {
            Route::Primary => "Primary online",
            Route::Mobile => "LTE backup active",
            Route::Offline => "No connection",
        }
    }
    fn accent(&self) -> Color {
        if self.light {
            Color::from_rgb8(0, 104, 101)
        } else {
            Color::from_rgb8(91, 222, 193)
        }
    }
    fn field(&self, id: usize, label: &'static str) -> View<'_> {
        column![
            text(label).size(14),
            text_input(label, &self.fields[id])
                .on_input(move |s| Msg::Edit(id, s))
                .secure(matches!(id, PIN | PASSWORD))
                .padding(11)
        ]
        .spacing(7)
        .into()
    }
    fn test(&self) -> View<'_> {
        button(if self.online {
            "Simulate outage"
        } else {
            "Restore primary"
        })
        .padding([10, 16])
        .on_press(Msg::Outage)
        .into()
    }
    fn traffic(&self) -> View<'_> {
        let (down, up) = self.samples.back().copied().unwrap_or_default();
        card(
            column![
                row![
                    text("LTE traffic").size(19),
                    horizontal_space(),
                    text("Last 60 seconds").size(14)
                ],
                row![
                    text(format!("Download   {down:.1} Mbps")).color(self.accent()),
                    text(format!("Upload   {up:.1} Mbps")).color(Color::from_rgb8(154, 133, 235))
                ]
                .spacing(26),
                canvas(Plot(&self.samples, self.accent()))
                    .width(Fill)
                    .height(154),
                row![
                    text("60s ago").size(12),
                    horizontal_space(),
                    text("Now").size(12)
                ]
            ]
            .spacing(13),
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
                text("Session data").size(18),
                text(format!("{:.1} MB", self.used)).size(27),
                progress_bar(0.0..=1., ratio.min(1.) as f32).height(6),
                text(match cap {
                    Some(v) => format!("{:.1}% of {v} GB   /   Display only", ratio * 100.),
                    None => "Enter a positive limit in GB".into(),
                })
                .size(14)
            ]
            .spacing(12),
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
                        column![
                            text("ACTIVE CONNECTION").size(12),
                            text(self.status())
                                .size(30)
                                .color(if self.link() == Route::Offline {
                                    Color::from_rgb8(224, 112, 89)
                                } else {
                                    self.accent()
                                })
                        ]
                        .spacing(6),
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
                .spacing(18)
            ),
            self.traffic(),
            row![
                container(self.usage()).width(FillPortion(1)),
                container(card(
                    column![
                        text("SIM7600G-H").size(18),
                        text(if self.sim {
                            "LTE   /   Band 3"
                        } else {
                            "SIM missing"
                        })
                        .size(24),
                        text(if self.sim {
                            "Demo carrier     -87 dBm"
                        } else {
                            "No signal data"
                        }),
                        button("Network details")
                            .style(button::text)
                            .on_press(Msg::Page(3))
                    ]
                    .spacing(8)
                ))
                .width(FillPortion(1))
            ]
            .spacing(14)
        ]
        .spacing(14)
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
            1 => column![self.traffic(), self.test()].spacing(18),
            2 => column![self.usage(), self.field(LIMIT, "Session limit (GB)")].spacing(20),
            3 => column![
                card(
                    column![
                        text("Modem source").size(20),
                        toggler(self.remote)
                            .label("Remote server")
                            .on_toggle(Msg::Remote),
                        if self.remote {
                            self.field(HOST, "Server address (preview only)")
                        } else {
                            text("Local USB   /   SIM7600G-H").into()
                        }
                    ]
                    .spacing(16)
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
                    .spacing(16)
                )
            ]
            .spacing(16),
            4 => {
                let can_preview =
                    !self.fields[PHONE].trim().is_empty() && !self.fields[BODY].trim().is_empty();
                let mut body = column![
                    self.field(PHONE, "Demo recipient"),
                    self.field(BODY, "Message"),
                    button("Add local preview")
                        .padding(10)
                        .on_press_maybe(can_preview.then_some(Msg::PreviewSms)),
                    text("Outbox previews").size(20)
                ]
                .spacing(16);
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
                .spacing(18)
            )],
            6 => column![card(
                column![
                    toggler(self.auto)
                        .label("Automatic LTE fallback")
                        .on_toggle(Msg::Auto),
                    text("Return to the primary link as soon as it recovers."),
                    text(self.status()).size(24),
                    self.test(),
                    toggler(self.sim)
                        .label("Simulate SIM present")
                        .on_toggle(Msg::Sim)
                ]
                .spacing(20)
            )],
            _ => {
                let mut log = column![
                    text("Simulated route history").size(19),
                    button("Clear history").on_press(Msg::Clear)
                ]
                .spacing(14);
                for e in &self.events {
                    log = log.push(text(e.as_str()));
                }
                column![card(log)]
            }
        }
    }
    fn view(&self) -> View<'_> {
        let mut nav = column![
            text("SIM7600").size(26).color(self.accent()),
            text("Router").size(17),
            iced::widget::vertical_space().height(22)
        ]
        .spacing(5);
        for (i, label) in PAGES.iter().enumerate() {
            nav = nav.push(
                button(text(*label).size(16))
                    .width(Fill)
                    .padding([11, 14])
                    .style(if self.page == i {
                        button::primary
                    } else {
                        button::text
                    })
                    .on_press(Msg::Page(i)),
            );
        }
        nav = nav.push(vertical_space()).push(
            button(if self.light {
                "Dark mode"
            } else {
                "Light mode"
            })
            .style(button::secondary)
            .padding(10)
            .width(Fill)
            .on_press(Msg::Theme),
        );
        let header = row![
            text(PAGES[self.page]).size(30),
            horizontal_space(),
            text(if self.remote {
                "Remote preview"
            } else {
                "USB preview"
            })
            .color(self.accent())
        ]
        .align_y(iced::Alignment::Center);
        row![
            container(nav)
                .padding(22)
                .width(212)
                .height(Fill)
                .style(container::rounded_box),
            container(
                column![
                    header,
                    text("Simulation only   /   Temporary data   /   Use sample values").size(14),
                    scrollable(container(self.content()).width(Fill).padding([0, 10])).height(Fill)
                ]
                .spacing(16)
            )
            .padding(24)
            .width(Fill)
        ]
        .into()
    }
}
fn card(body: Column<'_, Msg>) -> View<'_> {
    container(body)
        .style(|theme| container::Style {
            border: iced::Border::default().rounded(14),
            ..container::rounded_box(theme)
        })
        .width(Fill)
        .padding(20)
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
        for (download, color) in [(true, self.1), (false, Color::from_rgb8(154, 133, 235))] {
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
    panel.update(Msg::Tick);
    assert_eq!(panel.used, 0.);
    panel.update(Msg::Outage);
    panel.update(Msg::Tick);
    let used = panel.used;
    assert!(used > 0.);
    panel.update(Msg::Outage);
    panel.update(Msg::Tick);
    assert_eq!(panel.used, used);
    assert_eq!(panel.samples.back(), Some(&(0., 0.)));
    for i in 0..PAGES.len() {
        panel.update(Msg::Page(i));
        let _ = panel.view();
    }
}
