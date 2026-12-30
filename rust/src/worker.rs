use crate::{
    diagnostics,
    hid::{self, Event},
    protocol::{Device, Info, Link},
    settings::Settings,
};
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub const UPDATED: u32 = WM_APP + 2;
pub enum Update {
    Devices {
        devices: Vec<Info>,
        checked: Instant,
        scanned: bool,
    },
    LedFailure(String),
}
pub enum Command {
    Configure(Settings),
    Rescan,
    Stop,
}

pub struct Worker {
    commands: Sender<Command>,
    wake: Arc<Event>,
    stopping: Arc<AtomicBool>,
    pub updates: Receiver<Update>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn start(hwnd: HWND, settings: Settings) -> io::Result<Self> {
        let (commands, rx) = mpsc::channel();
        let (tx, updates) = mpsc::channel();
        let wake = Arc::new(Event::new(false)?);
        let event = wake.clone();
        let stopping = Arc::<AtomicBool>::default();
        let stop = stopping.clone();
        let window = hwnd as usize;
        let thread = thread::Builder::new()
            .name("Lowgi HID".into())
            .spawn(move || {
                monitor(&event, &stop, rx, settings, |devices| {
                    if tx.send(devices).is_ok()
                        && unsafe { PostMessageW(window as HWND, UPDATED, 0, 0) } == 0
                    {
                        diagnostics::error(&format!(
                            "Could not deliver tray update: {}",
                            io::Error::last_os_error()
                        ));
                    }
                });
            })?;
        Ok(Self {
            commands,
            wake,
            stopping,
            updates,
            thread: Some(thread),
        })
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.commands.send(cmd);
        self.wake.signal();
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        self.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct ReceiverState {
    link: Link,
    devices: Vec<Device>,
}

// Missing one battery reply doesn't invalidate the feature index or HID handles.
// Retry just the failed reads before falling back to full discovery.
fn retry_delay(failures: usize, known_device: bool) -> (Duration, bool) {
    if known_device && let Some(&seconds) = [1, 3, 6, 10].get(failures) {
        return (Duration::from_secs(seconds), false);
    }
    let seconds = [2, 5, 10, 15, 30, 60, 120][failures.min(6)];
    (Duration::from_secs(seconds), true)
}

#[test]
fn retry_known_battery_before_rescanning() {
    for (n, s) in [1, 3, 6, 10].into_iter().enumerate() {
        assert_eq!(retry_delay(n, true), (Duration::from_secs(s), false));
    }
    assert!(retry_delay(4, true).1);
    assert_eq!(retry_delay(0, false), (Duration::from_secs(2), true));
    assert_eq!(retry_delay(100, false), (Duration::from_secs(120), true));
}

fn scan(settings: &Settings, stopping: &Arc<AtomicBool>) -> Vec<ReceiverState> {
    match hid::enumerate() {
        Ok(ports) => ports
            .into_iter()
            // WaitForMultipleObjects allows 64 handles, including the wake event.
            .take(31)
            .map(|p| {
                let mut link = Link::new(p, stopping.clone());
                let devices = link.discover();
                settings.log(&format!("Discovered {} battery devices", devices.len()));
                ReceiverState { link, devices }
            })
            .collect(),
        Err(e) => {
            diagnostics::error(&format!("HID discovery failed: {e}"));
            vec![]
        }
    }
}

// One worker owns every HID handle. Sleep on pending reads and the command
// event until the next deadline, with no background tasks left by a rescan.
fn monitor(
    wake: &Event,
    stopping: &Arc<AtomicBool>,
    commands: Receiver<Command>,
    mut settings: Settings,
    send: impl Fn(Update),
) {
    let mut receivers: Vec<ReceiverState> = Vec::new();
    let mut previous = None;
    let mut scan_at = Some(Instant::now());
    let mut poll_at = Instant::now();
    let mut retry_at = None;
    let mut led_at = None;
    let mut retries = 0;
    let mut failures = 0;
    let mut battery_failures = HashSet::new();
    let mut led_failures = HashSet::new();
    let mut led_warned = HashSet::new();
    loop {
        let mut apply = false;
        let mut mode_changed = false;
        for cmd in commands.try_iter() {
            match cmd {
                Command::Stop => return,
                Command::Rescan => {
                    scan_at = Some(Instant::now());
                    failures = 0;
                }
                Command::Configure(new) => {
                    if settings.mode != new.mode {
                        mode_changed = true;
                        led_warned.clear();
                    }
                    if settings.minutes != new.minutes {
                        poll_at = Instant::now();
                    }
                    if settings.selected != new.selected
                        || settings.mode != new.mode
                        || settings.threshold != new.threshold
                    {
                        apply = true;
                        retries = 0;
                    }
                    settings = new;
                }
            }
        }
        let scanned = scan_at.is_some_and(|t| Instant::now() >= t);
        if scanned {
            // Retrying a sleeping device must not rewrite healthy devices' LEDs.
            let mut applied = HashMap::new();
            if failures > 0 {
                for r in &receivers {
                    for d in &r.devices {
                        applied.insert((r.link.port.key, d.info.id.clone()), d.applied);
                    }
                }
            }
            receivers.clear();
            receivers = scan(&settings, stopping);
            for r in &mut receivers {
                for d in &mut r.devices {
                    d.applied = applied
                        .remove(&(r.link.port.key, d.info.id.clone()))
                        .flatten();
                }
            }
            scan_at = None;
            poll_at = Instant::now();
            retries = 0;
        }
        let now = Instant::now();
        if now >= poll_at || retry_at.is_some_and(|t| now >= t) {
            let retry_only = now < poll_at;
            retry_at = None;
            let mut failed = receivers.is_empty();
            let mut failed_read = false;
            for entry in &mut receivers {
                failed |= entry.devices.is_empty();
                for device in &mut entry.devices {
                    if retry_only && device.info.battery.is_some() {
                        continue;
                    }
                    let started = Instant::now();
                    let result = device.poll(&mut entry.link);
                    if stopping.load(Ordering::Relaxed) {
                        return;
                    }
                    let d = &device.info;
                    match result {
                        Ok(b) => {
                            if battery_failures.remove(&d.id) {
                                diagnostics::event(&format!(
                                    "Battery recovered device={:?} slot={} {b:?}",
                                    d.name, device.slot
                                ));
                            }
                            settings.log(&format!(
                                "Battery device={:?} slot={} {b:?} reply_ms={}",
                                d.name,
                                device.slot,
                                started.elapsed().as_millis()
                            ));
                        }
                        Err(e) => {
                            failed = true;
                            failed_read |= !entry.link.broken;
                            let message = format!(
                                "Battery read failed device={:?} slot={} {e}",
                                d.name, device.slot
                            );
                            if battery_failures.insert(d.id.clone()) {
                                diagnostics::error(&message);
                            } else {
                                settings.log(&message);
                            }
                        }
                    }
                }
            }
            let mut infos: Vec<_> = receivers
                .iter()
                .flat_map(|r| &r.devices)
                .map(|d| d.info.clone())
                .collect();
            infos.sort_by(|a, b| a.id.cmp(&b.id));
            infos.dedup_by(|a, b| a.id == b.id);
            let mut missing = false;
            for (id, name) in &settings.selected {
                if !infos.iter().any(|d| d.id == *id) {
                    missing = true;
                    if battery_failures.insert(id.clone()) {
                        diagnostics::error(&format!(
                            "Battery unavailable device={name:?} not discovered, receivers={}",
                            receivers.len()
                        ));
                    }
                }
            }
            // A repeated failure is evidence for an alert. Never infer one from a UI timer.
            if previous.as_ref() != Some(&infos) || (missing && scanned) || failed_read {
                previous = Some(infos.clone());
                send(Update::Devices {
                    devices: infos,
                    checked: Instant::now(),
                    scanned,
                });
            }
            if !retry_only {
                poll_at = Instant::now() + Duration::from_secs(u64::from(settings.minutes) * 60);
            }
            if failed || missing {
                let (delay, rescan) = retry_delay(failures, failed_read);
                failures = (failures + 1).min(6);
                if scan_at.is_none() {
                    let what = if rescan { "discovery" } else { "battery read" };
                    settings.log(&format!("Retrying {what} in {} s", delay.as_secs()));
                    let deadline = Instant::now() + delay;
                    if rescan {
                        scan_at = Some(deadline);
                    } else {
                        retry_at = Some(deadline);
                    }
                }
            } else {
                failures = 0;
            }
            apply = true;
        }
        if apply || led_at.is_some_and(|t| Instant::now() >= t) {
            led_at = None;
            let mut success = true;
            for entry in &mut receivers {
                for device in &mut entry.devices {
                    if !settings.selected.contains_key(&device.info.id) {
                        device.applied = None;
                        led_warned.remove(&device.info.id);
                    } else if !device.supports_led() {
                        if mode_changed && device.info.kind == 3 {
                            diagnostics::error(&format!(
                                "LED mode={:?} device={:?} slot={} no supported lighting feature",
                                settings.mode, device.info.name, device.slot
                            ));
                            send(Update::LedFailure(device.info.id.clone()));
                        }
                    } else if let Some(b) = device.info.battery {
                        let desired = b.light(settings.mode, settings.threshold);
                        if device.applied == Some(desired) {
                            continue;
                        }
                        let result = device.apply(&mut entry.link, desired);
                        if stopping.load(Ordering::Relaxed) {
                            return;
                        }
                        let d = &device.info;
                        let details = format!(
                            "device={:?} slot={} mode={:?} target={desired:?} battery={}% status={:?} attempt={}/4",
                            d.name,
                            device.slot,
                            settings.mode,
                            b.percent,
                            b.status,
                            retries + 1
                        );
                        match result {
                            Ok(()) => {
                                if led_failures.remove(&d.id) {
                                    diagnostics::event(&format!("LED recovered {details}"));
                                }
                                led_warned.remove(&d.id);
                                settings.log(&format!("LED command acknowledged {details}"));
                            }
                            Err(e) => {
                                success = false;
                                led_failures.insert(d.id.clone());
                                let terminal = retries == 3 || entry.link.broken;
                                let status = if terminal { "failed" } else { "retrying" };
                                diagnostics::error(&format!("LED {status} {details} {e}"));
                                if terminal && led_warned.insert(d.id.clone()) {
                                    send(Update::LedFailure(d.id.clone()));
                                }
                            }
                        }
                    }
                }
            }
            if success || retries == 3 {
                retries = 0;
            } else if retries < 3 {
                retries += 1;
                settings.log("LED command failed, retrying");
                led_at = Some(Instant::now() + Duration::from_millis(300 * retries));
            }
        }
        if receivers.iter().any(|r| r.link.changed || r.link.broken) {
            for r in &mut receivers {
                if r.link.changed {
                    for d in &mut r.devices {
                        d.applied = None;
                    }
                }
                r.link.changed = false;
            }
            receivers.retain(|r| !r.link.broken);
            scan_at = Some(Instant::now() + Duration::from_millis(750));
        }
        let mut handles = vec![wake.raw()];
        handles.extend(receivers.iter().flat_map(|r| r.link.port.events()));
        let deadline = scan_at
            .into_iter()
            .chain(retry_at)
            .chain(led_at)
            .fold(poll_at, Instant::min);
        match hid::wait(&handles, deadline.saturating_duration_since(Instant::now())) {
            Ok(Some(i)) if i != 0 => {
                let entry = &mut receivers[(i - 1) / 2];
                match entry.link.read(Duration::ZERO) {
                    Ok(Some(report)) if entry.devices.iter().any(|d| d.battery_event(&report)) => {
                        poll_at = Instant::now()
                    }
                    Err(e) => diagnostics::error(&format!("Receiver event: {e}")),
                    _ => {}
                }
            }
            Err(e) => {
                diagnostics::error(&format!("HID wait failed: {e}"));
                receivers.clear();
                scan_at = Some(Instant::now() + Duration::from_secs(2));
            }
            _ => {}
        }
    }
}
