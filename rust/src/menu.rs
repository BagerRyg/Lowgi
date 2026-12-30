mod paint;
use crate::{
    diagnostics,
    hid::wide,
    icons, later,
    protocol::{Info, MODES, Mode},
    settings::{self, INTERVALS, Settings, THRESHOLDS},
};
use paint::{Canvas, Palette, measure};
use std::{io, ptr::null_mut};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            Shell::{SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Device(String, String),
    Numeric,
    Warnings,
    Threshold(u8),
    Mode(Mode),
    Interval(u8),
    Theme(bool),
    Startup,
    Logging,
    Diagnostics,
    Rescan,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Main,
    Devices,
    Threshold,
    Led,
    Advanced,
    Interval,
    About,
    Notice,
    Alert,
    Tip,
}

#[derive(Clone)]
enum Kind {
    Open(Page),
    Choose(Action),
    Rule,
    Caption,
    Text(i32),
    Body,
    Link(&'static str),
    Close,
    Cross,
}
struct Item {
    rect: Rect,
    label: String,
    kind: Kind,
    checked: bool,
}
impl Item {
    fn new(label: impl Into<String>, kind: Kind) -> Self {
        Self {
            label: label.into(),
            kind,
            rect: Rect::default(),
            checked: false,
        }
    }
    fn check(label: impl Into<String>, action: Action, checked: bool) -> Self {
        Self {
            checked,
            ..Self::new(label, Kind::Choose(action))
        }
    }
    fn selectable(&self) -> bool {
        !matches!(
            self.kind,
            Kind::Rule | Kind::Text(_) | Kind::Body | Kind::Caption
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}
impl Rect {
    fn contains(self, pt: POINT) -> bool {
        pt.x >= self.x && pt.x < self.x + self.w && pt.y >= self.y && pt.y < self.y + self.h
    }
    fn inset(self, amount: i32) -> Self {
        Self {
            x: self.x + amount,
            y: self.y + amount,
            w: self.w - 2 * amount,
            h: self.h - 2 * amount,
        }
    }
    fn union(self, b: Self) -> Self {
        let x = self.x.min(b.x);
        let y = self.y.min(b.y);
        Self {
            x,
            y,
            w: (self.x + self.w).max(b.x + b.w) - x,
            h: (self.y + self.h).max(b.y + b.h) - y,
        }
    }
    fn place(mut self, area: Self) -> Self {
        self.x = self.x.clamp(area.x, area.x + (area.w - self.w).max(0));
        self.y = self.y.clamp(area.y, area.y + (area.h - self.h).max(0));
        self
    }
}
#[derive(Clone, Copy)]
struct Scale(i32);
impl Scale {
    fn px(self, n: i32) -> i32 {
        (self.0 * n + 48) / 96
    }
    fn rect(self, x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            x: self.px(x),
            y: self.px(y),
            w: self.px(x + w) - self.px(x),
            h: self.px(y + h) - self.px(y),
        }
    }
}

struct Panel {
    page: Page,
    bounds: Rect,
    items: Vec<Item>,
    parent_row: usize,
    left: bool,
    offset: usize,
}
impl Panel {
    fn new(page: Page) -> Self {
        Self {
            page,
            bounds: Rect::default(),
            items: vec![],
            parent_row: 0,
            left: false,
            offset: 0,
        }
    }
    fn position(&mut self, area: Rect, x: i32, y: i32) {
        let placed = Rect {
            x,
            y,
            ..self.bounds
        }
        .place(area);
        for i in &mut self.items {
            i.rect.x += placed.x - self.bounds.x;
            i.rect.y += placed.y - self.bounds.y;
        }
        self.bounds = placed;
    }
    fn menu(
        page: Page,
        s: &Settings,
        devices: &[Info],
        scale: Scale,
        area: Rect,
        offset: usize,
    ) -> Self {
        use Action::*;
        use Page::*;
        let mut out = Self::new(page);
        let rows = &mut out.items;
        let open = |text: &str, p| Item::new(text, Kind::Open(p));
        match page {
            Main => {
                rows.push(open("Devices", Devices));
                rows.push(Item::check("Display Numeric Icon", Numeric, s.numeric));
                rows.push(Item::check("Warn about low battery", Warnings, s.warnings));
                rows.push(open("Low battery threshold", Page::Threshold));
                rows.push(open("Mouse LED", Led));
                rows.push(open("Advanced", Advanced));
                rows.push(Item::new("", Kind::Rule));
            }
            Devices => {
                let max = ((area.h - scale.px(57)) / scale.px(34)).max(1) as usize;
                out.offset = offset.min(devices.len().saturating_sub(max));
                for d in devices.iter().skip(out.offset).take(max) {
                    let label = if d.battery.is_some() {
                        d.name.clone()
                    } else {
                        icons::label(d)
                    };
                    rows.push(Item::check(
                        label,
                        Device(d.id.clone(), d.name.clone()),
                        s.selected.contains_key(&d.id),
                    ));
                }
                if !devices.is_empty() {
                    rows.push(Item::new("", Kind::Rule));
                }
                rows.push(Item::new("Rediscover Devices", Kind::Choose(Rescan)));
            }
            Page::Threshold => {
                for t in THRESHOLDS {
                    rows.push(Item::check(
                        format!("{t}%"),
                        Action::Threshold(t),
                        s.threshold == t,
                    ));
                }
            }
            Led => {
                for (m, text) in MODES {
                    rows.push(Item::check(text, Mode(m), s.mode == m));
                }
            }
            Advanced => {
                rows.push(open("Update interval", Page::Interval));
                rows.push(Item::check(
                    "Autostart with Windows",
                    Startup,
                    settings::autostart(),
                ));
                rows.push(Item::check("Enable debug logging", Logging, s.logging));
                rows.push(Item::new(
                    "Open diagnostics folder",
                    Kind::Choose(Diagnostics),
                ));
                rows.push(open("About Lowgi", About));
            }
            Page::Interval => {
                let custom = (!INTERVALS.contains(&s.minutes)).then_some(s.minutes);
                for m in INTERVALS.into_iter().chain(custom) {
                    rows.push(Item::check(
                        format!("{m} min"),
                        Action::Interval(m),
                        s.minutes == m,
                    ));
                }
            }
            _ => unreachable!(),
        }
        let minimum = match page {
            Main => 270,
            Advanced => 190,
            Devices => 160,
            _ => 130,
        };
        let width = (measure(scale, 14, rows.iter().map(|r| r.label.as_str())) + scale.px(82))
            .max(scale.px(minimum))
            .min(scale.px(420))
            .min(area.w);
        let mut y = 5;
        let padding = scale.px(5);
        for row in rows.iter_mut() {
            let h = if matches!(row.kind, Kind::Rule) {
                13
            } else {
                34
            };
            row.rect = Rect {
                x: padding,
                y: scale.px(y),
                w: width - 2 * padding,
                h: scale.px(y + h) - scale.px(y),
            };
            y += h;
        }
        if page == Main {
            for (x, y, w, h, action) in [
                (9, y + 3, 196, 28, Quit),
                (207, y + 5, 26, 24, Theme(false)),
                (235, y + 5, 26, 24, Theme(true)),
            ] {
                rows.push(Item {
                    rect: scale.rect(x, y, w, h),
                    ..Item::new("", Kind::Choose(action))
                });
            }
            y += 34;
        }
        out.bounds.w = width;
        out.bounds.h = scale.px(y + 5);
        out
    }

    fn tip(scale: Scale, text: String, area: Rect) -> Self {
        let mut out = Self::new(Page::Tip);
        let width = (measure(scale, 12, std::iter::once(text.as_str())) + scale.px(14)).min(area.w);
        out.bounds = Rect {
            x: 0,
            y: 0,
            w: width,
            h: scale.px(30),
        };
        out.items.push(Item {
            rect: out.bounds.inset(scale.px(6)),
            ..Item::new(text, Kind::Text(12))
        });
        out
    }
    fn dialog(scale: Scale, page: Page, caption: &str) -> Self {
        let mut out = Self::new(page);
        out.bounds = scale.rect(0, 0, 390, 258);
        out.items.push(Item {
            rect: scale.rect(1, 1, 354, 34),
            ..Item::new(caption, Kind::Caption)
        });
        out.items.push(Item {
            rect: scale.rect(355, 1, 34, 34),
            ..Item::new("×", Kind::Cross)
        });
        out
    }
    fn notice(scale: Scale, title: &str, body: &str, alert: bool) -> Self {
        let mut out = Self::dialog(
            scale,
            if alert { Page::Alert } else { Page::Notice },
            "Lowgi",
        );
        out.items.push(Item {
            rect: scale.rect(20, 51, 350, 25),
            ..Item::new(title, Kind::Text(17))
        });
        let mut rect = scale.rect(20, 82, 350, 0);
        rect.h = paint::paragraph_height(scale, body, rect.w);
        out.items.push(Item {
            rect,
            ..Item::new(body, Kind::Body)
        });
        out.bounds.h = rect.y + rect.h + scale.px(20);
        if !alert {
            let mut ok = scale.rect(288, 0, 82, 30);
            ok.y = out.bounds.h;
            out.items.push(Item {
                rect: ok,
                ..Item::new("OK", Kind::Close)
            });
            out.bounds.h += ok.h + scale.px(18);
        }
        out
    }
    fn about(scale: Scale) -> Self {
        let mut out = Self::dialog(scale, Page::About, "About Lowgi");
        let mut add = |r, label: &str, kind| {
            out.items.push(Item {
                rect: r,
                ..Item::new(label, kind)
            })
        };
        add(
            scale.rect(19, 52, 352, 24),
            "Lowgi by RygTech",
            Kind::Text(17),
        );
        add(
            scale.rect(19, 83, 352, 18),
            "Low battery indicator for Logitech devices.",
            Kind::Text(13),
        );
        add(
            scale.rect(19, 115, 352, 18),
            concat!("Version ", env!("CARGO_PKG_VERSION"), " (Build: Dec. 2026)"),
            Kind::Text(13),
        );
        for (y, parts) in [
            (
                147,
                vec![
                    ("URL: ", None),
                    ("Rygtech.org", Some("https://rygtech.org")),
                    ("  |  Contact: ", None),
                    ("hello@rygtech.org", Some("mailto:hello@rygtech.org")),
                ],
            ),
            (
                173,
                vec![
                    ("Report bugs on ", None),
                    ("GitHub", Some("https://github.com/BagerRyg/Lowgi")),
                ],
            ),
        ] {
            let mut x = scale.px(19);
            for (label, url) in parts {
                let w = measure(scale, 13, std::iter::once(label));
                add(
                    Rect {
                        x,
                        y: scale.px(y),
                        w: w + 1,
                        h: scale.px(20),
                    },
                    label,
                    url.map_or(Kind::Text(13), Kind::Link),
                );
                x += w;
            }
        }
        add(scale.rect(299, 211, 72, 28), "Close", Kind::Close);
        out
    }
}

type Hit = (usize, usize);
pub const HOVER: usize = 10;
pub const CONFIRM: usize = 11;
pub const DISMISS: usize = 12;

pub fn open(hwnd: HWND, target: &str) -> io::Result<()> {
    let path = wide(target);
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        hwnd,
        lpVerb: w!("open"),
        lpFile: path.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut launch) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
pub enum Input {
    Open(POINT),
    Tip(u32, POINT),
    EndTip,
    Move(POINT),
    Leave,
    Down(POINT),
    Up(POINT),
    Wheel(i32),
    Key(u16),
    Blur,
    Timer(usize),
}

pub struct Popup {
    panels: Vec<Panel>,
    scale: Scale,
    area: Rect,
    hot: Option<Hit>,
    pressed: Option<Hit>,
    previous: Option<POINT>,
    confirming: bool,
    pending: Option<Hit>,
}

impl Default for Popup {
    fn default() -> Self {
        Self {
            panels: vec![],
            scale: Scale(96),
            area: Rect::default(),
            hot: None,
            pressed: None,
            previous: None,
            confirming: false,
            pending: None,
        }
    }
}
impl Popup {
    pub fn visible(&self) -> bool {
        !self.panels.is_empty()
    }
    pub fn error(&mut self, hwnd: HWND, s: &Settings, title: &str, error: &io::Error) {
        diagnostics::error(&format!("{title}: {error}"));
        self.notice(hwnd, s, title, &error.to_string(), false);
    }
    pub fn notice(&mut self, hwnd: HWND, s: &Settings, title: &str, body: &str, alert: bool) {
        self.hide(hwnd);
        let mut at = POINT::default();
        if !alert {
            unsafe {
                GetCursorPos(&mut at);
            }
        }
        self.screen(at);
        let area = self.area;
        if area.w <= 0 {
            diagnostics::error("Could not locate monitor for notice");
            return;
        }
        let mut panel = Panel::notice(self.scale, title, body, alert);
        let dx = area.w - panel.bounds.w;
        let dy = area.h - panel.bounds.h;
        if alert {
            let gap = self.scale.px(12);
            panel.position(area, area.x + dx - gap, area.y + dy - gap);
        } else {
            panel.position(area, area.x + dx / 2, area.y + dy / 2);
        }
        self.panels.push(panel);
        self.draw(hwnd, s);
        if !self.visible() {
            return;
        }
        if alert {
            unsafe {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            later(hwnd, DISMISS, 12000);
        } else {
            self.focus(hwnd);
        }
    }
    fn focus(&self, hwnd: HWND) {
        if self.visible() {
            unsafe {
                ShowWindow(hwnd, SW_SHOW);
                SetForegroundWindow(hwnd);
                SetFocus(hwnd);
            }
        }
    }
    fn root(&self) -> Option<Page> {
        self.panels.first().map(|p| p.page)
    }
    fn hit(&self, pos: POINT) -> Option<Hit> {
        self.panels.iter().enumerate().rev().find_map(|(p, panel)| {
            panel
                .items
                .iter()
                .position(|i| {
                    i.rect.contains(pos) && (i.selectable() || matches!(i.kind, Kind::Caption))
                })
                .map(|i| (p, i))
        })
    }
    fn item(&self, (p, i): Hit) -> &Item {
        &self.panels[p].items[i]
    }
    fn paint(&self, light: bool) -> io::Result<Canvas> {
        let mut palette = Palette::new(light);
        if self.root() == Some(Page::Tip) {
            palette.bg = if light { 0xd0d0d0 } else { 0x2e2e2e };
            palette.border = palette.bg;
            palette.text = if light { 0x010101 } else { 0xffffff };
        }
        let bounds = self
            .panels
            .iter()
            .map(|p| p.bounds)
            .reduce(Rect::union)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let mut canvas = Canvas::new(bounds, self.scale)?;
        let px = |n| self.scale.px(n);
        let c = &palette;
        for (p, panel) in self.panels.iter().enumerate() {
            let bounds = panel.bounds;
            let radius = match panel.page {
                Page::About | Page::Notice | Page::Alert => 8,
                Page::Tip => 5,
                _ => 6,
            };
            canvas.fill(bounds, px(radius), c.border);
            canvas.fill(bounds.inset(px(1)), px(radius - 1), c.bg);
            if matches!(panel.page, Page::About | Page::Notice | Page::Alert) {
                let title = Rect {
                    h: px(34),
                    ..bounds.inset(px(1))
                };
                canvas.fill(title, px(7), c.title);
                canvas.fill(
                    Rect {
                        y: title.y + px(10),
                        h: px(24),
                        ..title
                    },
                    0,
                    c.title,
                );
            }
            for (i, row) in panel.items.iter().enumerate() {
                let r = row.rect;
                let active = self.hot == Some((p, i))
                    || self.panels.get(p + 1).is_some_and(|s| s.parent_row == i);
                let down = self.pressed == Some((p, i)) && active;
                let hover = if down { c.pressed } else { c.hover };
                let centered = |canvas: &mut Canvas, label: &str, size| {
                    canvas.text(r, label, size, c.text, true, false)
                };
                match &row.kind {
                    Kind::Rule => {
                        canvas.fill(
                            Rect {
                                x: r.x + px(10),
                                y: r.y + px(6),
                                w: r.w - 2 * px(10),
                                h: px(1),
                            },
                            0,
                            c.border,
                        );
                    }
                    Kind::Choose(Action::Theme(sun)) => {
                        let selected = *sun == light;
                        let border = if selected { c.accent } else { c.border };
                        let fill = if selected {
                            c.pressed
                        } else if active {
                            hover
                        } else {
                            c.button
                        };
                        let t = if selected { 2 } else { 1 };
                        canvas.fill(r, px(4), border);
                        canvas.fill(r.inset(px(t)), px(4 - t), fill);
                        canvas.theme_icon(r, *sun, c.text);
                    }
                    Kind::Choose(Action::Quit) => {
                        if active {
                            canvas.fill(r, px(4), if down { c.danger_down } else { c.danger });
                        }
                        canvas.text(
                            Rect {
                                x: r.x + px(34),
                                w: r.w - px(34),
                                ..r
                            },
                            if self.confirming {
                                "Confirm to Quit"
                            } else {
                                "Quit"
                            },
                            14,
                            c.text,
                            false,
                            false,
                        );
                    }
                    Kind::Caption => {
                        let x = r.x + px(14);
                        let y = r.y + px(12);
                        let battery = Rect {
                            x,
                            y,
                            w: px(16),
                            h: px(10),
                        };
                        canvas.fill(battery, px(2), c.accent);
                        canvas.fill(battery.inset(px(1)), px(1), c.title);
                        canvas.fill(
                            Rect {
                                x: x + px(2),
                                y: y + px(2),
                                w: px(8),
                                h: px(6),
                            },
                            px(1),
                            c.accent,
                        );
                        canvas.fill(
                            Rect {
                                x: x + px(17),
                                y: y + px(3),
                                w: px(2),
                                h: px(4),
                            },
                            px(1),
                            c.accent,
                        );
                        canvas.text(
                            Rect {
                                x: r.x + px(40),
                                ..r
                            },
                            &row.label,
                            13,
                            c.text,
                            false,
                            false,
                        );
                    }
                    Kind::Cross => {
                        if active {
                            canvas.fill(r.inset(px(2)), px(4), hover);
                        }
                        centered(&mut canvas, &row.label, 19);
                    }
                    Kind::Close if panel.page == Page::Notice => {
                        canvas.fill(r, px(5), if active { c.text } else { c.accent });
                        if !down {
                            canvas.fill(r.inset(px(1)), px(4), c.accent);
                        }
                        canvas.text(r, &row.label, 14, c.bg, true, false);
                    }
                    Kind::Close => {
                        canvas.fill(r, px(4), if active { c.accent } else { c.border });
                        canvas.fill(r.inset(px(1)), px(3), if active { hover } else { c.button });
                        centered(&mut canvas, &row.label, 13);
                    }
                    Kind::Link(_) => canvas.text(
                        r,
                        &row.label,
                        13,
                        if active { c.text } else { c.accent },
                        false,
                        true,
                    ),
                    Kind::Text(size) => canvas.text(r, &row.label, *size, c.text, false, false),
                    Kind::Body => canvas.paragraph(r, &row.label, c.secondary),
                    _ => {
                        if active {
                            canvas.fill(r, px(4), hover);
                        }
                        let slot = Rect { w: px(34), ..r };
                        if row.checked {
                            canvas.text(slot, "✓", 18, c.text, true, false);
                        }
                        if let Kind::Open(page) = row.kind
                            && page != Page::About
                        {
                            if panel.left {
                                canvas.text(slot, "‹", 20, c.text, true, false);
                            } else {
                                canvas.text(
                                    Rect {
                                        x: r.x + r.w - px(26),
                                        w: px(26),
                                        ..r
                                    },
                                    "›",
                                    20,
                                    c.text,
                                    true,
                                    false,
                                );
                            }
                        }
                        let label = Rect {
                            x: r.x + px(34),
                            w: (r.w - px(63)).max(1),
                            ..r
                        };
                        canvas.text(label, &row.label, 14, c.text, false, false);
                    }
                }
            }
        }
        Ok(canvas)
    }

    fn draw(&mut self, hwnd: HWND, s: &Settings) {
        if self.panels.is_empty() {
            return;
        }
        if let Err(e) = self.paint(s.light).and_then(|mut c| c.present(hwnd)) {
            diagnostics::error(&format!("Popup drawing failed: {e}"));
            self.hide(hwnd);
        }
    }

    fn hide(&mut self, hwnd: HWND) {
        if self.panels.is_empty() {
            return;
        }
        *self = Self::default();
        unsafe {
            KillTimer(hwnd, HOVER);
            KillTimer(hwnd, CONFIRM);
            KillTimer(hwnd, DISMISS);
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            ShowWindow(hwnd, SW_HIDE);
            // Release the last layered bitmap while the tray listener is idle.
            let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
            SetWindowLongW(hwnd, GWL_EXSTYLE, style & !(WS_EX_LAYERED as i32));
            SetWindowLongW(hwnd, GWL_EXSTYLE, style);
        }
    }

    fn screen(&mut self, at: POINT) {
        unsafe {
            let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return;
            }
            let mut dpi = 96;
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut 0) != 0 {
                dpi = 96;
            }
            self.scale = Scale(dpi.clamp(96, 768) as i32);
            let r = info.rcWork;
            self.area = Rect {
                x: r.left,
                y: r.top,
                w: r.right - r.left,
                h: r.bottom - r.top,
            }
            .inset(self.scale.px(4));
        }
    }
    fn layout(&mut self, at: POINT, s: &Settings, devices: &[Info]) {
        let mut panel = Panel::menu(Page::Main, s, devices, self.scale, self.area, 0);
        let a = self.area;
        let x = at.x - panel.bounds.w / 2;
        let y = if at.y <= a.y {
            a.y
        } else if at.y >= a.y + a.h {
            a.y + a.h - panel.bounds.h
        } else {
            at.y - panel.bounds.h - self.scale.px(6)
        };
        panel.position(a, x, y);
        panel.left = self.opens_left(panel.bounds);
        self.panels.push(panel);
    }
    fn opens_left(&self, r: Rect) -> bool {
        let left = r.x - self.area.x;
        let right = self.area.x + self.area.w - r.x - r.w;
        // Leave room for both Advanced and its Update interval submenu.
        right < self.scale.px(390) && left > right
    }
    fn child(&mut self, (p, i): Hit, s: &Settings, devices: &[Info], offset: usize) {
        let Some(row) = self.panels.get(p).and_then(|p| p.items.get(i)) else {
            return;
        };
        let Kind::Open(page) = row.kind else {
            return;
        };
        if page == Page::About {
            return;
        }
        let panel = &self.panels[p];
        let r = panel.bounds;
        let mut sub = Panel::menu(page, s, devices, self.scale, self.area, offset);
        let gap = self.scale.px(4);
        let x = if panel.left {
            r.x - gap - sub.bounds.w
        } else {
            r.x + r.w + gap
        };
        sub.position(self.area, x, row.rect.y);
        sub.left = panel.left;
        sub.parent_row = i;
        self.panels.truncate(p + 1);
        self.panels.push(sub);
    }
    pub fn refresh(&mut self, hwnd: HWND, s: &Settings, devices: &[Info]) {
        if self.root() != Some(Page::Main) {
            return;
        }
        let open: Vec<_> = self
            .panels
            .iter()
            .skip(1)
            .map(|p| (p.parent_row, p.offset))
            .collect();
        let r = self.panels[0].bounds;
        let mut root = Panel::menu(Page::Main, s, devices, self.scale, self.area, 0);
        root.position(self.area, r.x, r.y);
        root.left = self.opens_left(root.bounds);
        self.panels = vec![root];
        for (p, (i, offset)) in open.into_iter().enumerate() {
            self.child((p, i), s, devices, offset);
        }
        self.pressed = None;
        self.pending = None;
        if let Some((p, i)) = self.hot
            && self
                .panels
                .get(p)
                .and_then(|panel| panel.items.get(i))
                .is_none()
        {
            self.hot = None;
        }
        self.draw(hwnd, s);
    }

    fn hover(&mut self, hwnd: HWND, pos: POINT, s: &Settings) {
        let last = self.previous.replace(pos);
        let hit = self.hit(pos);
        let hand = hit.is_some_and(|h| {
            matches!(
                self.item(h).kind,
                Kind::Choose(Action::Theme(_) | Action::Quit)
                    | Kind::Link(_)
                    | Kind::Cross
                    | Kind::Close
            )
        });
        unsafe {
            SetCursor(LoadCursorW(
                null_mut(),
                if hand { IDC_HAND } else { IDC_ARROW },
            ));
            TrackMouseEvent(&mut TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            });
        }
        if self.pending.or(self.hot) == hit {
            return;
        }
        unsafe {
            KillTimer(hwnd, HOVER);
        }
        self.pending = None;
        let Some((p, i)) = hit else {
            self.hot = None;
            self.draw(hwnd, s);
            return;
        };
        let open = self.panels.get(p + 1);
        // Keep the current flyout while moving diagonally across adjacent rows.
        let aiming = last.is_some_and(|prev| {
            open.is_some_and(|sub| {
                let side = if self.panels[p].left {
                    sub.bounds.x + sub.bounds.w
                } else {
                    sub.bounds.x
                };
                let dx = pos.x - prev.x;
                if dx == 0 || (side - pos.x).signum() != dx.signum() {
                    return false;
                }
                let y = pos.y as f64 + (side - pos.x) as f64 * (pos.y - prev.y) as f64 / dx as f64;
                let margin = self.scale.px(6);
                y >= f64::from(sub.bounds.y - margin)
                    && y <= f64::from(sub.bounds.y + sub.bounds.h + margin)
            })
        });
        let switching = open.is_some_and(|sub| sub.parent_row != i);
        let flyout = matches!(self.item((p,i)).kind,Kind::Open(page) if page!=Page::About);
        if switching || open.is_none() && flyout {
            self.pending = hit;
            later(hwnd, HOVER, if aiming || !flyout { 300 } else { 120 });
        }
        if !aiming || !switching {
            self.hot = hit;
            self.draw(hwnd, s);
        }
    }

    fn key(&mut self, key: u16, hwnd: HWND, s: &Settings, devices: &[Info]) -> Option<Hit> {
        unsafe {
            KillTimer(hwnd, HOVER);
        }
        self.pending = None;
        let p = self.panels.len() - 1;
        let panel = &self.panels[p];
        let focus = self.hot.filter(|h| h.0 == p);
        let next = if panel.left { VK_LEFT } else { VK_RIGHT };
        match key {
            VK_ESCAPE if p == 0 => self.hide(hwnd),
            VK_ESCAPE | VK_LEFT | VK_RIGHT if p > 0 && key != next => {
                self.hot = Some((p - 1, panel.parent_row));
                self.panels.pop();
            }
            VK_DOWN | VK_UP | VK_TAB | VK_HOME | VK_END => {
                let items: Vec<_> = panel
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.selectable())
                    .map(|(i, _)| (p, i))
                    .collect();
                let n = items.len();
                if n == 0 {
                    return None;
                }
                let current = focus.and_then(|h| items.iter().position(|k| *k == h));
                let idx = match key {
                    VK_HOME => 0,
                    VK_END => n - 1,
                    VK_UP => (current.unwrap_or(0) + n - 1) % n,
                    _ => current.map_or(0, |i| (i + 1) % n),
                };
                self.hot = Some(items[idx]);
            }
            VK_RETURN | VK_SPACE | VK_RIGHT | VK_LEFT => {
                if let Some(h) = focus {
                    if matches!(self.item(h).kind,Kind::Open(page) if page!=Page::About) {
                        if key == next
                            || key == VK_RETURN
                            || key == VK_SPACE
                            || (p == 0 && key == VK_RIGHT)
                        {
                            self.child(h, s, devices, 0);
                            self.hot = Some((p + 1, 0));
                        }
                    } else if key == VK_RETURN || key == VK_SPACE {
                        return Some(h);
                    }
                } else if matches!(panel.page, Page::About | Page::Notice | Page::Alert)
                    && matches!(key, VK_RETURN | VK_SPACE)
                {
                    self.hide(hwnd);
                }
            }
            _ => return None,
        }
        self.draw(hwnd, s);
        None
    }
    fn activate(&mut self, h: Hit, hwnd: HWND, s: &Settings, devices: &[Info]) -> Option<Action> {
        self.pending = None;
        unsafe {
            KillTimer(hwnd, HOVER);
        }
        self.panels.truncate(h.0 + 1);
        match self.item(h).kind.clone() {
            Kind::Open(Page::About) => {
                let mut about = Panel::about(self.scale);
                let a = self.area;
                about.position(
                    a,
                    a.x + (a.w - about.bounds.w) / 2,
                    a.y + (a.h - about.bounds.h) / 2,
                );
                self.panels = vec![about];
                self.hot = None;
            }
            Kind::Open(_) => self.child(h, s, devices, 0),
            Kind::Choose(Action::Quit) if !self.confirming => {
                self.confirming = true;
                later(hwnd, CONFIRM, 5000);
            }
            Kind::Choose(action) => {
                if matches!(action, Action::Diagnostics | Action::Rescan | Action::Quit) {
                    self.hide(hwnd);
                }
                return Some(action);
            }
            Kind::Cross | Kind::Close => self.hide(hwnd),
            Kind::Link(url) => {
                if let Err(e) = open(hwnd, url) {
                    self.error(hwnd, s, "Could not open link", &e);
                    return None;
                }
            }
            _ => {}
        }
        self.draw(hwnd, s);
        None
    }
    pub fn input(
        &mut self,
        hwnd: HWND,
        input: Input,
        s: &Settings,
        devices: &[Info],
    ) -> Option<Action> {
        match input {
            Input::Open(at) => {
                if self.root() == Some(Page::Main) {
                    return None;
                }
                self.hide(hwnd);
                self.screen(at);
                if self.area.w <= 0 {
                    return None;
                }
                self.layout(at, s, devices);
                self.draw(hwnd, s);
                self.focus(hwnd);
            }
            Input::Tip(id, at) if self.root().is_none() || self.root() == Some(Page::Tip) => {
                let d = s
                    .selected
                    .keys()
                    .nth(id.saturating_sub(1) as usize)
                    .and_then(|k| devices.iter().find(|d| d.id == *k));
                let text = d.map_or_else(|| "Lowgi • Select a device".into(), icons::label);
                self.screen(at);
                if self.area.w <= 0 {
                    return None;
                }
                let mut tip = Panel::tip(self.scale, text, self.area);
                tip.position(
                    self.area,
                    at.x - tip.bounds.w / 2,
                    at.y - tip.bounds.h - self.scale.px(12),
                );
                self.panels = vec![tip];
                self.draw(hwnd, s);
                if !self.panels.is_empty() {
                    unsafe {
                        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    }
                }
            }
            Input::EndTip if self.root() == Some(Page::Tip) => self.hide(hwnd),
            Input::Blur if !matches!(self.root(), Some(Page::Notice | Page::Alert)) => {
                self.hide(hwnd)
            }
            _ if self.panels.is_empty() || self.root() == Some(Page::Tip) => {}
            Input::Move(p) => self.hover(hwnd, p, s),
            Input::Leave => {
                self.pending = None;
                self.hot = None;
                unsafe {
                    KillTimer(hwnd, HOVER);
                }
                if self.panels.len() > 1 {
                    later(hwnd, HOVER, 300);
                }
                self.draw(hwnd, s);
            }
            Input::Down(pos) => {
                self.pressed = self.hit(pos);
                if self
                    .pressed
                    .is_some_and(|h| matches!(self.item(h).kind, Kind::Caption))
                {
                    self.pressed = None;
                    let mut r = RECT::default();
                    unsafe {
                        SendMessageW(
                            hwnd,
                            WM_NCLBUTTONDOWN,
                            HTCAPTION as usize,
                            ((pos.y as u16 as usize) << 16 | pos.x as u16 as usize) as isize,
                        );
                        GetWindowRect(hwnd, &mut r);
                    }
                    self.panels[0].position(self.area, r.left, r.top);
                } else if self.pressed.is_some() {
                    self.hot = self.pressed;
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
                self.draw(hwnd, s);
            }
            Input::Up(pos) => {
                let pressed = self.pressed.take();
                unsafe {
                    if GetCapture() == hwnd {
                        ReleaseCapture();
                    }
                }
                if let Some(h) = pressed
                    && Some(h) == self.hit(pos)
                {
                    return self.activate(h, hwnd, s, devices);
                }
                self.draw(hwnd, s);
            }
            Input::Key(k) => {
                if let Some(h) = self.key(k, hwnd, s, devices) {
                    return self.activate(h, hwnd, s, devices);
                }
            }
            Input::Wheel(delta) => {
                if let Some(p) = self.panels.get(1)
                    && p.page == Page::Devices
                {
                    let offset = p.offset.saturating_add_signed(-delta.signum() as isize);
                    self.child((0, p.parent_row), s, devices, offset);
                    self.draw(hwnd, s);
                }
            }
            Input::Timer(HOVER) => {
                if let Some(h) = self.pending.take() {
                    self.hot = Some(h);
                    self.panels.truncate(h.0 + 1);
                    self.child(h, s, devices, 0);
                } else if self.hot.is_none() {
                    self.panels.truncate(1);
                }
                self.draw(hwnd, s);
            }
            Input::Timer(CONFIRM) => {
                self.confirming = false;
                self.draw(hwnd, s);
            }
            Input::Timer(DISMISS) if self.root() == Some(Page::Alert) => self.hide(hwnd),
            _ => {}
        }
        None
    }
}

#[cfg(test)]
pub fn check_popup(hwnd: HWND, s: &Settings, devices: &[Info]) {
    let mut popup = Popup::default();
    let mut at = POINT::default();
    unsafe {
        GetCursorPos(&mut at);
    }
    popup.input(hwnd, Input::Tip(1, at), s, devices);
    assert_eq!(popup.root(), Some(Page::Tip));
    popup.input(hwnd, Input::EndTip, s, devices);
    assert!(!popup.visible());
    popup.input(hwnd, Input::Open(at), s, devices);
    assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0);
    let center = |r: Rect| POINT {
        x: r.x + r.w / 2,
        y: r.y + r.h / 2,
    };
    let row = center(popup.item((0, 3)).rect);
    popup.input(hwnd, Input::Move(row), s, devices);
    assert_eq!(popup.pending, Some((0, 3)));
    popup.input(hwnd, Input::Timer(HOVER), s, devices);
    let five = center(popup.item((1, 1)).rect);
    popup.input(hwnd, Input::Down(five), s, devices);
    assert_eq!(
        popup.input(hwnd, Input::Up(five), s, devices),
        Some(Action::Threshold(5))
    );
    popup.refresh(hwnd, s, devices);
    std::thread::sleep(std::time::Duration::from_millis(220));
    popup.input(hwnd, Input::Key(VK_ESCAPE), s, devices);
    // Verify actions without applying them to the live app.
    let mut press = |key| popup.input(hwnd, Input::Key(key), s, devices);
    press(VK_DOWN);
    press(VK_RETURN);
    assert_eq!(press(VK_RETURN), Some(Action::Mode(MODES[0].0)));
    press(VK_ESCAPE);
    press(VK_END);
    assert_eq!(press(VK_SPACE), Some(Action::Theme(true)));
    press(VK_UP);
    assert_eq!(press(VK_SPACE), Some(Action::Theme(false)));
    press(VK_UP);
    assert_eq!(press(VK_RETURN), None);
    assert_eq!(press(VK_RETURN), Some(Action::Quit));
    assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example(dpi: i32, light: bool) -> (Popup, Settings) {
        let s = Settings {
            light,
            numeric: true,
            warnings: true,
            threshold: 10,
            ..Default::default()
        };
        let mut popup = Popup {
            scale: Scale(dpi),
            area: Rect {
                x: -2560,
                y: 0,
                w: 2560,
                h: 1400,
            },
            ..Default::default()
        };
        popup.layout(POINT { x: -10, y: 1420 }, &s, &[]);
        (popup, s)
    }

    #[test]
    fn flyout_placement_and_hit_testing() {
        for dpi in [96, 120, 144, 168, 192] {
            let (mut popup, s) = example(dpi, false);
            let root = popup.panels[0].bounds;
            assert_eq!(root.w, popup.scale.px(270));
            assert_eq!(root.h, popup.scale.px(261));
            popup.child((0, 5), &s, &[], 0);
            popup.child((1, 0), &s, &[], 0);
            assert_eq!(popup.panels.len(), 3);
            for (p, panel) in popup.panels.iter().enumerate() {
                assert_eq!(panel.bounds, panel.bounds.place(popup.area));
                if p > 0 {
                    assert!(panel.bounds.x + panel.bounds.w < popup.panels[p - 1].bounds.x);
                }
                for (i, item) in panel.items.iter().enumerate() {
                    let r = item.rect;
                    assert_eq!(
                        popup.hit(POINT {
                            x: r.x + r.w / 2,
                            y: r.y + r.h / 2
                        }),
                        item.selectable().then_some((p, i))
                    );
                }
            }
        }
    }

    #[test]
    fn notice_colors_and_layout() {
        for dpi in [96, 120, 144, 168, 192] {
            let (mut popup, _) = example(dpi, false);
            for alert in [false, true] {
                let panel = Panel::notice(popup.scale, crate::RUNNING, crate::QUIT_FIRST, alert);
                assert!(
                    panel
                        .items
                        .iter()
                        .all(|i| i.rect.place(panel.bounds) == i.rect)
                );
                assert_eq!(
                    panel.items.iter().filter(|i| i.selectable()).count(),
                    if alert { 1 } else { 2 }
                );
                popup.panels = vec![panel];
                for light in [false, true] {
                    let mut image = popup.paint(light).unwrap();
                    let at = |y| (image.bounds.w * popup.scale.px(y) + popup.scale.px(8)) as usize;
                    let (header, body) = (at(15), at(60));
                    let pixels = image.buffer();
                    assert_eq!(pixels[header], if light { 0xfff3f4f6 } else { 0xff161b22 });
                    assert_eq!(pixels[body], if light { 0xffffffff } else { 0xff0d1117 });
                }
            }
        }
    }

    #[test]
    fn render_reference_sizes() {
        let (mut popup, s) = example(168, false);
        popup.paint(false).unwrap().preview("menu-dark");
        popup.child((0, 3), &s, &[], 0);
        popup.paint(false).unwrap().preview("menu-threshold");
        popup.child((0, 5), &s, &[], 0);
        popup.child((1, 0), &s, &[], 0);
        popup.paint(true).unwrap().preview("menu-light");
        popup.panels = vec![Panel::about(popup.scale)];
        popup.paint(false).unwrap().preview("menu-about");
        popup.panels = vec![Panel::notice(
            popup.scale,
            crate::RUNNING,
            crate::QUIT_FIRST,
            false,
        )];
        popup.paint(false).unwrap().preview("already-running");
        popup.paint(true).unwrap().preview("already-running-light");
        popup.panels = vec![Panel::notice(
            popup.scale,
            "Mouse LED update failed",
            "Could not apply lighting to PRO 2 LIGHTSPEED. See Advanced → Open diagnostics folder.",
            true,
        )];
        popup.paint(false).unwrap().preview("alert-dark");
        example(96, false)
            .0
            .paint(false)
            .unwrap()
            .preview("menu-96");
    }
}
