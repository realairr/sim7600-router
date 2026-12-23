use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

pub struct Tray {
    icon: TrayIcon,
    connect: MenuItem,
    lte: Option<bool>,
}

impl Tray {
    /// Must run on the main thread. Clicks arrive as "open", "connect" or "quit".
    pub fn new(clicked: impl Fn(String) + Send + Sync + 'static) -> Result<Self, String> {
        let text = |e: &dyn std::fmt::Display| format!("No tray icon: {e}");
        let connect = MenuItem::with_id("connect", "Use 4G now", true, None);
        let menu = Menu::with_items(&[
            &MenuItem::with_id("open", "Open", true, None),
            &connect,
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "Quit", true, None),
        ])
        .map_err(|e| text(&e))?;
        let icon = TrayIconBuilder::new()
            .with_tooltip("SIM7600 Router")
            .with_icon(image(false).map_err(|e| text(&e))?)
            .with_menu(Box::new(menu))
            .build()
            .map_err(|e| text(&e))?;
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            clicked(event.id.0)
        })));
        Ok(Self {
            icon,
            connect,
            lte: None,
        })
    }

    pub fn show(&mut self, lte: bool) {
        if self.lte.replace(lte) == Some(lte) {
            return;
        }
        self.connect
            .set_text(if lte { "Disconnect 4G" } else { "Use 4G now" });
        let _ = self.icon.set_icon(image(lte).ok());
        let _ = self.icon.set_tooltip(Some(if lte {
            "SIM7600 Router: 4G connected"
        } else {
            "SIM7600 Router"
        }));
    }
}

const SIZE: u32 = 32;

/// Four signal bars, dim while LTE is off.
fn pixels(lte: bool) -> Vec<u8> {
    let shade = if lte { 255 } else { 150 };
    (0..SIZE * SIZE)
        .flat_map(|i| {
            let (x, y) = (i % SIZE, i / SIZE);
            let bar = x / 8;
            let filled = x % 8 < 6 && y >= 24 - bar * 7 && y < 30;
            [shade, shade, shade, if filled { 255 } else { 0 }]
        })
        .collect()
}

fn image(lte: bool) -> Result<Icon, tray_icon::BadIcon> {
    Icon::from_rgba(pixels(lte), SIZE, SIZE)
}

#[test]
fn icon_is_valid() {
    assert!(image(true).is_ok());
    assert!(pixels(false).chunks(4).any(|p| p[3] == 255));
}
