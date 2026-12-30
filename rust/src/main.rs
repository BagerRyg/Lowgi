#![cfg_attr(not(test), windows_subsystem = "windows")]

mod diagnostics;
mod hid;
mod icons;
mod menu;
mod protocol;
mod settings;
mod worker;

use menu::{Action, Input};
use protocol::Info;
use settings::Settings;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::ClientToScreen,
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{
            Controls::WM_MOUSELEAVE,
            HiDpi::*,
            Shell::{
                NIN_POPUPCLOSE, NIN_POPUPOPEN, NIN_SELECT, NINF_KEY, QUNS_ACCEPTS_NOTIFICATIONS,
                SHQueryUserNotificationState,
            },
            WindowsAndMessaging::*,
        },
    },
    core::w,
};
use worker::{Command, Update, Worker};

const RESCAN: usize = 1;
const MIN_WARNING_MINUTES: u8 = 10;
const RESTORE: usize = 3;
const HEARTBEAT: usize = 4;
static TASKBAR: AtomicU32 = AtomicU32::new(0);

enum Event {
    Updated,
    Menu(Input),
    Rescan,
    Restore,
    Heartbeat,
    Quit,
}
thread_local! {static QUEUE:RefCell<VecDeque<Event>>=const{RefCell::new(VecDeque::new())};}

fn later(hwnd: HWND, id: usize, ms: u32) {
    unsafe {
        if SetTimer(hwnd, id, ms, None) == 0 {
            diagnostics::error(&format!(
                "Timer {id} failed: {}",
                io::Error::last_os_error()
            ));
        }
    }
}

// Menu tracking and shell calls can re-enter this procedure. Mutate the app
// only after they return to the outer message loop.
unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let point = |v: usize| POINT {
        x: v as i16 as i32,
        y: (v >> 16) as i16 as i32,
    };
    let event = match msg {
        icons::TRAY => {
            let id = (lparam as u32) >> 16;
            let code = lparam as u32 & 0xffff;
            let input = match code {
                NIN_POPUPOPEN => Input::Tip(id, point(wparam)),
                NIN_POPUPCLOSE => Input::EndTip,
                NIN_SELECT => Input::Open(point(wparam)),
                event if event == NIN_SELECT | NINF_KEY => Input::Open(point(wparam)),
                WM_CONTEXTMENU if id != 0 => Input::Open(point(wparam)),
                WM_CONTEXTMENU | WM_LBUTTONUP | WM_RBUTTONUP => {
                    let mut at = POINT::default();
                    unsafe {
                        GetCursorPos(&mut at);
                    }
                    Input::Open(at)
                }
                _ => return 0,
            };
            Event::Menu(input)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let mut at = point(lparam as usize);
            unsafe {
                ClientToScreen(hwnd, &mut at);
            }
            Event::Menu(match msg {
                WM_MOUSEMOVE => Input::Move(at),
                WM_LBUTTONDOWN => Input::Down(at),
                _ => Input::Up(at),
            })
        }
        WM_MOUSELEAVE => Event::Menu(Input::Leave),
        WM_MOUSEWHEEL => Event::Menu(Input::Wheel((wparam >> 16) as i16 as i32)),
        // Holding Enter or Space must not confirm Quit on a key repeat.
        WM_KEYDOWN if matches!(wparam, 13 | 32) && lparam & (1 << 30) != 0 => return 0,
        WM_KEYDOWN => Event::Menu(Input::Key(wparam as u16)),
        WM_ACTIVATE if wparam as u16 as u32 == WA_INACTIVE => Event::Menu(Input::Blur),
        worker::UPDATED => Event::Updated,
        WM_DEVICECHANGE if wparam as u32 == DBT_DEVNODES_CHANGED => {
            later(hwnd, RESCAN, 900);
            return 1;
        }
        WM_POWERBROADCAST
            if matches!(
                wparam as u32,
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL
            ) =>
        {
            later(hwnd, RESCAN, 1500);
            return 1;
        }
        WM_TIMER if wparam == HEARTBEAT => Event::Heartbeat,
        WM_TIMER => {
            unsafe {
                KillTimer(hwnd, wparam);
            }
            match wparam {
                RESCAN => Event::Rescan,
                RESTORE => Event::Restore,
                menu::HOVER | menu::CONFIRM | menu::DISMISS => Event::Menu(Input::Timer(wparam)),
                _ => return 0,
            }
        }
        WM_CLOSE if unsafe { IsWindowVisible(hwnd) } != 0 => Event::Menu(Input::Key(27)),
        WM_CLOSE => Event::Quit,
        WM_ENDSESSION if wparam != 0 => Event::Quit,
        id if id != 0 && id == TASKBAR.load(Ordering::Relaxed) => Event::Restore,
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    };
    QUEUE.with_borrow_mut(|q| q.push_back(event));
    unsafe {
        PostMessageW(hwnd, WM_NULL, 0, 0);
    }
    0
}

fn window() -> io::Result<HWND> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        TASKBAR.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: GetModuleHandleW(null()),
            lpszClassName: w!("LowgiRustTray"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(io::Error::last_os_error());
        }
        // The tray listener doubles as a frameless popup when the menu is open.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST,
            class.lpszClassName,
            w!("Lowgi"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            class.hInstance,
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(hwnd)
    }
}

const RUNNING: &str = "Lowgi is already running";
const QUIT_FIRST: &str = "Quit Lowgi from the system tray, then try again.";

fn startup_notice(hwnd: HWND, title: &str, body: &str) {
    let s = Settings::for_notice();
    let mut popup = menu::Popup::default();
    popup.notice(hwnd, &s, title, body, false);
    if popup.visible() {
        let result = event_loop(|e| {
            match e {
                Event::Menu(input) => {
                    popup.input(hwnd, input, &s, &[]);
                }
                Event::Quit => return false,
                _ => {}
            }
            popup.visible()
        });
        if let Err(e) = result {
            diagnostics::error(&format!("Startup notice failed: {e}"));
        }
    }
}

struct App {
    hwnd: HWND,
    popup: menu::Popup,
    alerts: VecDeque<(u32, &'static str, String)>,
    worker: Worker,
    settings: Settings,
    devices: Vec<Info>,
    warned: HashSet<String>,
    missing: HashMap<String, Outage>,
    icon_count: u32,
}

struct Outage {
    since: Instant,
    last_check: Instant,
    failures: u32,
    notified: bool,
}

impl Outage {
    fn should_notify(&mut self, checked: Instant, minutes: u8, can_show: bool) -> bool {
        let minimum = Duration::from_secs(60 * u64::from(minutes.max(MIN_WARNING_MINUTES)));
        // A long suspend between polls must not count as multiple retries.
        if self.notified
            || !can_show
            || self.last_check != checked
            || self.failures < 3
            || checked.saturating_duration_since(self.since) < minimum
        {
            return false;
        }
        self.notified = true;
        true
    }
}

fn track_readings(
    devices: &[Info],
    s: &Settings,
    missing: &mut HashMap<String, Outage>,
    checked: Instant,
) {
    missing.retain(|id, _| s.selected.contains_key(id));
    for device in devices {
        if device.battery.is_some() || !s.selected.contains_key(&device.id) {
            missing.remove(&device.id);
            continue;
        }
        let outage = missing.entry(device.id.clone()).or_insert(Outage {
            since: checked,
            last_check: checked,
            failures: 0,
            notified: false,
        });
        outage.last_check = checked;
        outage.failures = outage.failures.saturating_add(1);
    }
}

fn reconcile(devices: &mut Vec<Info>, settings: &mut Settings) {
    if settings.auto_select && settings.selected.is_empty() && devices.len() == 1 {
        let d = &devices[0];
        settings.selected.insert(d.id.clone(), d.name.clone());
        settings.auto_select = false;
    }
    for (id, name) in &mut settings.selected {
        if let Some(d) = devices.iter_mut().find(|d| &d.id == id) {
            name.clone_from(&d.name);
            // Only use the cache for presentation, never for LED commands or low alerts.
            if let Some(b) = d.battery {
                settings.last_percent.insert(id.clone(), b.percent);
                d.last_percent = None;
            } else {
                d.last_percent = settings.last_percent.get(id).copied();
            }
        } else {
            devices.push(Info {
                id: id.clone(),
                name: name.clone(),
                kind: 3,
                battery: None,
                last_percent: settings.last_percent.get(id).copied(),
            });
        }
    }
}

impl App {
    fn new(hwnd: HWND, settings: Settings) -> io::Result<Self> {
        let worker = Worker::start(hwnd, settings.clone())?;
        let mut app = Self {
            hwnd,
            popup: menu::Popup::default(),
            alerts: VecDeque::new(),
            settings,
            worker,
            devices: vec![],
            warned: HashSet::new(),
            missing: HashMap::new(),
            icon_count: 0,
        };
        reconcile(&mut app.devices, &mut app.settings);
        app.render();
        Ok(app)
    }
    fn render(&mut self) {
        let s = &self.settings;
        let mut count = 0;
        let mut ok = true;
        self.warned
            .retain(|id| s.warnings && s.selected.contains_key(id));
        for key in s.selected.keys() {
            let Some(d) = self.devices.iter().find(|d| d.id == *key) else {
                continue;
            };
            count += 1;
            ok &= icons::update(self.hwnd, count, Some(d), s);
            if let Some(b) = d.battery {
                if s.warnings && b.low(s.threshold) {
                    if self.warned.insert(key.clone()) {
                        self.alerts.push_back((
                            count,
                            "Low battery",
                            format!("{} battery is at {}%.", d.name, b.percent),
                        ));
                    }
                } else {
                    self.warned.remove(key);
                }
            }
        }
        if count == 0 {
            count = 1;
            ok &= icons::update(self.hwnd, count, None, s);
        }
        for n in count + 1..=self.icon_count {
            icons::remove(self.hwnd, n);
        }
        self.icon_count = count;
        self.popup.refresh(self.hwnd, s, &self.devices);
        if !ok {
            diagnostics::error("Tray icon update failed, retrying in 3 seconds");
            later(self.hwnd, RESTORE, 3000);
        }
    }
    fn save(&mut self) {
        if let Err(e) = self.settings.save() {
            self.popup
                .error(self.hwnd, &self.settings, "Could not save settings", &e);
        }
        self.worker.send(Command::Configure(self.settings.clone()));
    }

    fn action(&mut self, action: Action) -> bool {
        let s = &mut self.settings;
        match action {
            Action::Device(id, name) => {
                s.auto_select = false;
                if s.selected.remove(&id).is_none() {
                    if let Some(b) = self
                        .devices
                        .iter()
                        .find(|d| d.id == id)
                        .and_then(|d| d.battery)
                    {
                        s.last_percent.insert(id.clone(), b.percent);
                    }
                    s.selected.insert(id, name);
                } else {
                    self.missing.remove(&id);
                    s.last_percent.remove(&id);
                    self.devices.retain(|d| d.id != id || d.battery.is_some());
                }
            }
            Action::Numeric => s.numeric = !s.numeric,
            Action::Warnings => s.warnings = !s.warnings,
            Action::Threshold(p) => s.threshold = p,
            Action::Mode(m) => s.mode = m,
            Action::Interval(n) => s.minutes = n,
            Action::Logging => {
                s.logging = !s.logging;
                diagnostics::event(&format!("Debug logging enabled={}", s.logging));
            }
            Action::Diagnostics => {
                if let Err(e) = menu::open(self.hwnd, &diagnostics::folder().to_string_lossy()) {
                    self.popup
                        .error(self.hwnd, s, "Could not open diagnostics folder", &e);
                }
                return true;
            }
            Action::Theme(light) => s.light = light,
            Action::Startup => {
                if let Err(e) = settings::set_autostart(!settings::autostart()) {
                    self.popup
                        .error(self.hwnd, s, "Could not change autostart", &e);
                }
                self.popup.refresh(self.hwnd, s, &self.devices);
                return true;
            }
            Action::Rescan => {
                self.worker.send(Command::Rescan);
                return true;
            }
            Action::Quit => return false,
        }
        self.save();
        self.render();
        true
    }

    fn handle(&mut self, e: Event) -> bool {
        match e {
            Event::Updated => {
                let mut last_check = None;
                while let Ok(update) = self.worker.updates.try_recv() {
                    let (mut devices, checked, scanned) = match update {
                        Update::Devices {
                            devices,
                            checked,
                            scanned,
                        } => (devices, checked, scanned),
                        Update::LedFailure(id) => {
                            if let Some((i, (_, name))) = self
                                .settings
                                .selected
                                .iter()
                                .enumerate()
                                .find(|(_, (k, _))| **k == id)
                            {
                                self.alerts.push_back((
                                    i as u32 + 1,
                                    "Mouse LED update failed",
                                    format!(
                                        "Could not apply lighting to {name}. See Advanced → Open diagnostics folder."
                                    ),
                                ));
                            }
                            continue;
                        }
                    };
                    let old = self.settings.clone();
                    let polled = devices.len();
                    reconcile(&mut devices, &mut self.settings);
                    last_check = Some(checked);
                    // Reconcile appends absent devices. Only a real scan checked those.
                    let observed = if scanned {
                        &devices[..]
                    } else {
                        &devices[..polled]
                    };
                    track_readings(observed, &self.settings, &mut self.missing, checked);
                    if self.devices == devices && old == self.settings {
                        continue;
                    }
                    self.devices = devices;
                    if old.selected != self.settings.selected
                        || old.auto_select != self.settings.auto_select
                    {
                        self.save();
                    } else if old.last_percent != self.settings.last_percent
                        && let Err(e) = self.settings.save()
                    {
                        diagnostics::error(&format!("Could not save battery cache: {e}"));
                    }
                    self.render();
                }
                // Only act on a fresh failure after processing any queued recovery.
                if let Some(checked) = last_check
                    && checked.elapsed() < Duration::from_secs(5)
                {
                    self.report_missing(checked);
                }
            }
            Event::Rescan => self.worker.send(Command::Rescan),
            Event::Restore => self.render(),
            Event::Heartbeat => diagnostics::heartbeat(),
            Event::Menu(input) => {
                if let Some(action) =
                    self.popup
                        .input(self.hwnd, input, &self.settings, &self.devices)
                {
                    return self.action(action);
                }
            }
            Event::Quit => return false,
        }
        true
    }

    fn can_show_alert(&self) -> bool {
        if self.settings.light {
            return true;
        }
        if self.popup.visible() {
            return false;
        }
        let mut state = 0;
        unsafe {
            SHQueryUserNotificationState(&mut state) != 0 || state == QUNS_ACCEPTS_NOTIFICATIONS
        }
    }
    fn report_missing(&mut self, checked: Instant) {
        if self.missing.is_empty() || !self.alerts.is_empty() {
            return;
        }
        let can_show = self.can_show_alert();
        for (i, (key, name)) in self.settings.selected.iter().enumerate() {
            let Some(outage) = self.missing.get_mut(key) else {
                continue;
            };
            // Never queue an unavailable warning for delivery after the mouse wakes.
            if outage.should_notify(checked, self.settings.minutes, can_show) {
                let title = "Battery reading unavailable";
                let elapsed = checked.duration_since(outage.since).as_secs() / 60;
                let body = format!(
                    "No battery reply from {name} for {elapsed} minutes. Wake it or use Devices → Rediscover Devices."
                );
                diagnostics::event(&format!(
                    "Battery warning device={name:?} missing={}s failures={}",
                    checked.duration_since(outage.since).as_secs(),
                    outage.failures
                ));
                if self.settings.light {
                    icons::warn(self.hwnd, i as u32 + 1, title, &body);
                } else {
                    self.popup
                        .notice(self.hwnd, &self.settings, title, &body, true);
                    break;
                }
            }
        }
    }
    fn show_alerts(&mut self) {
        if self.alerts.is_empty() {
            return;
        }
        // Native notifications inherit the shell theme independently of Lowgi.
        if self.settings.light {
            for (id, title, body) in self.alerts.drain(..) {
                icons::warn(self.hwnd, id, title, &body);
            }
        } else {
            if !self.can_show_alert() {
                // Retry on the next heartbeat, keeping the latest alerts while away.
                self.alerts.drain(..self.alerts.len().saturating_sub(16));
                return;
            }
            if let Some((_, title, body)) = self.alerts.pop_front() {
                self.popup
                    .notice(self.hwnd, &self.settings, title, &body, true);
            }
        }
    }
    fn run(&mut self) -> io::Result<()> {
        self.show_alerts();
        event_loop(|e| {
            if !self.handle(e) {
                return false;
            }
            self.show_alerts();
            true
        })
    }
}
fn event_loop(mut handle: impl FnMut(Event) -> bool) -> io::Result<()> {
    let mut msg = MSG::default();
    loop {
        unsafe {
            match GetMessageW(&mut msg, null_mut(), 0, 0) {
                -1 => return Err(io::Error::last_os_error()),
                0 => return Ok(()),
                _ => {}
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        while let Some(e) = QUEUE.with_borrow_mut(VecDeque::pop_front) {
            if !handle(e) {
                return Ok(());
            }
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        for i in 1..=self.icon_count {
            icons::remove(self.hwnd, i);
        }
    }
}

const INSTANCE: *const u16 = w!(r"Local\LowgiUI.SingleInstance");
fn run(hwnd: HWND) -> io::Result<()> {
    // Share the original mutex so two versions cannot compete for LED control.
    let _instance = unsafe {
        let handle = CreateMutexW(null(), 0, INSTANCE);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let mutex = OwnedHandle::from_raw_handle(handle);
        if exists {
            drop(mutex);
            startup_notice(hwnd, RUNNING, QUIT_FIRST);
            return Ok(());
        }
        mutex
    };
    let (_session, unclean) = diagnostics::Session::begin();
    let settings = Settings::load()?;
    diagnostics::event(&format!(
        "interval={} min threshold={}% mode={:?} selected={} debug={}",
        settings.minutes,
        settings.threshold,
        settings.mode,
        settings.selected.len(),
        settings.logging
    ));
    later(hwnd, HEARTBEAT, 60_000);
    let mut app = App::new(hwnd, settings)?;
    if unclean {
        app.alerts.push_back((
            1,
            "Lowgi closed unexpectedly",
            "See Advanced → Open diagnostics folder for the previous session.".into(),
        ));
    }
    app.run()
}

fn main() {
    let diagnostics = diagnostics::install(diagnostics::folder());
    // Enable per-monitor DPI and create the themed surface before any notice.
    let hwnd = match window() {
        Ok(hwnd) => hwnd,
        Err(e) => {
            diagnostics::error(&format!("Could not create Lowgi window: {e}"));
            return;
        }
    };
    if let Err(e) = diagnostics {
        startup_notice(hwnd, "Could not initialize diagnostics", &e.to_string());
    }
    if let Err(e) = run(hwnd) {
        diagnostics::error(&format!("Lowgi could not start: {e}"));
        startup_notice(hwnd, "Lowgi could not start", &e.to_string());
    }
    unsafe {
        DestroyWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "briefly shows the duplicate-launch notice and tests dismissal"]
    fn startup_notices() {
        let hwnd = window().unwrap();
        let s = Settings::for_notice();
        println!("Saved light theme: {}", s.light);
        // Keep the duplicate path deterministic even if the primary app exits.
        let _guard = unsafe {
            let h = CreateMutexW(null(), 0, INSTANCE);
            assert!(!h.is_null());
            println!(
                "Existing Lowgi instance: {}",
                GetLastError() == ERROR_ALREADY_EXISTS
            );
            OwnedHandle::from_raw_handle(h)
        };
        let file = settings::dir().join("settings.json");
        let before = std::fs::read(&file).ok();
        unsafe {
            assert_ne!(PostMessageW(hwnd, WM_KEYDOWN, 13, 0), 0);
        }
        run(hwnd).unwrap();
        assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
        assert_eq!(before, std::fs::read(file).ok());
        let mut popup = menu::Popup::default();
        popup.notice(hwnd, &s, RUNNING, QUIT_FIRST, false);
        assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0);
        popup.input(hwnd, Input::Key(27), &s, &[]);
        assert!(!popup.visible());
        popup.notice(hwnd, &s, "Lowgi", "Notification test", true);
        assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0);
        popup.input(hwnd, Input::Timer(menu::DISMISS), &s, &[]);
        assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
        unsafe {
            DestroyWindow(hwnd);
        }
    }

    #[test]
    #[ignore = "requires Explorer and a Logitech receiver, temporarily displays a tray icon"]
    fn tray_and_receiver() {
        use std::time::{Duration, Instant};
        let hwnd = window().unwrap();
        let settings = Settings {
            auto_select: false,
            warnings: false,
            light: Settings::for_notice().light,
            ..Default::default()
        };
        let legacy = settings::legacy();
        {
            // No devices selected on the worker, so these checks cannot change lighting.
            let mut app = App::new(hwnd, settings.clone()).unwrap();
            let Update::Devices { devices, .. } = app
                .worker
                .updates
                .recv_timeout(Duration::from_secs(8))
                .unwrap()
            else {
                panic!("unexpected LED event");
            };
            let device = devices
                .iter()
                .find(|d| d.battery.is_some())
                .expect("no battery data");
            if let Some(s) = &legacy {
                println!(
                    "Matches old device selection: {}",
                    s.selected.contains_key(&device.id)
                );
            }
            println!("{}", icons::label(device));
            assert!(icons::update(hwnd, 1, Some(device), &settings));
            menu::check_popup(hwnd, &settings, &devices);
            app.devices = devices;
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            app.run().unwrap();
            let now = Instant::now();
            drop(app);
            assert!(now.elapsed() < Duration::from_secs(2));
        }
        unsafe {
            DestroyWindow(hwnd);
        }
    }

    #[test]
    fn temporary_read_failures_recover_without_warnings() {
        let start = Instant::now();
        let mut s = Settings::default();
        s.selected.insert("1".into(), "Mouse".into());
        let mut missing = HashMap::new();
        let mut previous = Vec::new();
        reconcile(&mut previous, &mut s);
        previous[0].battery = Some(protocol::Battery {
            percent: 99,
            status: protocol::Status::Discharging,
        });
        reconcile(&mut previous, &mut s);
        assert_eq!(s.last_percent["1"], 99);
        let mut s: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        for seconds in [0, 2, 7, 18, 48, 108, 599] {
            let checked = start + Duration::from_secs(seconds);
            let mut devices = vec![];
            reconcile(&mut devices, &mut s);
            track_readings(&devices, &s, &mut missing, checked);
            assert_eq!(devices[0].last_percent, Some(99));
            assert!(devices[0].battery.is_none());
            assert!(icons::label(&devices[0]).contains("retrying"));
            assert!(
                !missing
                    .get_mut("1")
                    .unwrap()
                    .should_notify(checked, s.minutes, true)
            );
            previous = devices;
        }
        let mut recovered = previous.clone();
        recovered[0].battery = Some(protocol::Battery {
            percent: 98,
            status: protocol::Status::Discharging,
        });
        reconcile(&mut recovered, &mut s);
        track_readings(
            &recovered,
            &s,
            &mut missing,
            start + Duration::from_secs(600),
        );
        assert!(missing.is_empty());
        assert_eq!(recovered[0].last_percent, None);
        assert_eq!(s.last_percent["1"], 98);
        assert_eq!(icons::label(&recovered[0]), "Mouse, 98%");
    }

    #[test]
    fn persistent_failures_are_independent_and_only_warn_once() {
        let start = Instant::now();
        let mut s = Settings::default();
        let mut missing = HashMap::new();
        s.selected.insert("1".into(), "Mouse".into());
        let mut devices = vec![];
        reconcile(&mut devices, &mut s);
        track_readings(&devices, &s, &mut missing, start);
        track_readings(&devices, &s, &mut missing, start + Duration::from_secs(30));
        s.selected.insert("2".into(), "Keyboard".into());
        reconcile(&mut devices, &mut s);
        let now = start + Duration::from_secs(600);
        track_readings(&devices, &s, &mut missing, now);
        assert!(
            !missing
                .get_mut("2")
                .unwrap()
                .should_notify(now, s.minutes, true)
        );
        let first = missing.get_mut("1").unwrap();
        assert!(!first.should_notify(now, s.minutes, false));
        assert!(first.should_notify(now, s.minutes, true));
        assert!(!first.should_notify(now + Duration::from_secs(600), s.minutes, true));
        s.selected.clear();
        track_readings(&devices, &s, &mut missing, now);
        assert!(missing.is_empty());
    }

    #[test]
    fn warning_waits_for_longer_intervals_and_multiple_retries() {
        let start = Instant::now();
        for minutes in [1u8, 5, 10, 15, 20, 30, 60, 255] {
            let deadline = start + Duration::from_secs(60 * u64::from(minutes.max(10)));
            let mut outage = Outage {
                since: start,
                last_check: deadline,
                failures: 2,
                notified: false,
            };
            assert!(!outage.should_notify(deadline, minutes, true));
            outage.failures = 3;
            outage.last_check = deadline - Duration::from_secs(1);
            assert!(!outage.should_notify(deadline - Duration::from_secs(1), minutes, true));
            assert!(!outage.should_notify(deadline, minutes, true));
            outage.last_check = deadline;
            assert!(outage.should_notify(deadline, minutes, true));
        }
    }

    #[test]
    fn selection_survives_disconnect() {
        let mut s = Settings::default();
        let mut devices = vec![Info {
            id: "1".into(),
            name: "Mouse".into(),
            kind: 3,
            battery: None,
            last_percent: None,
        }];
        reconcile(&mut devices, &mut s);
        assert!(s.selected.contains_key("1"));
        devices.clear();
        reconcile(&mut devices, &mut s);
        assert_eq!(&devices[0].name, "Mouse");
        s.selected.clear();
        reconcile(&mut devices, &mut s);
        assert!(s.selected.is_empty());
    }
}
