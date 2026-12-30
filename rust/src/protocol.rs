use crate::{diagnostics, hid::Port};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Mode {
    #[default]
    Dynamic,
    White,
    Grey,
    LowBattery,
    Off,
}
pub const MODES: [(Mode, &str); 5] = [
    (Mode::Dynamic, "Dynamic"),
    (Mode::White, "Bright White"),
    (Mode::Grey, "Dim White"),
    (Mode::LowBattery, "Low Battery"),
    (Mode::Off, "Always Off"),
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Discharging,
    Charging,
    Full,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub status: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Light {
    Off,
    Rgb([u8; 3]),
}

impl Battery {
    pub fn low(self, threshold: u8) -> bool {
        self.percent <= threshold && !matches!(self.status, Status::Charging | Status::Full)
    }
    pub fn light(self, mode: Mode, threshold: u8) -> Light {
        match mode {
            Mode::Off => Light::Off,
            Mode::White => Light::Rgb([255; 3]),
            Mode::Dynamic if self.percent == 100 || self.status == Status::Full => {
                Light::Rgb([0, 255, 0])
            }
            Mode::Dynamic if self.percent <= threshold => Light::Rgb([128, 0, 0]),
            Mode::LowBattery if self.low(threshold) => Light::Rgb([255, 0, 0]),
            _ => Light::Rgb([128; 3]),
        }
    }
}

// Same discharge curve and strict boundary comparison as Battery1001.cs.
const MV: [u16; 100] = [
    4186, 4156, 4143, 4133, 4122, 4113, 4103, 4094, 4086, 4075, 4067, 4059, 4051, 4043, 4035, 4027,
    4019, 4011, 4003, 3997, 3989, 3983, 3976, 3969, 3961, 3955, 3949, 3942, 3935, 3929, 3922, 3916,
    3909, 3902, 3896, 3890, 3883, 3877, 3870, 3865, 3859, 3853, 3848, 3842, 3837, 3833, 3828, 3824,
    3819, 3815, 3811, 3808, 3804, 3800, 3797, 3793, 3790, 3787, 3784, 3781, 3778, 3775, 3772, 3770,
    3767, 3764, 3762, 3759, 3757, 3754, 3751, 3748, 3744, 3741, 3737, 3734, 3730, 3726, 3724, 3720,
    3717, 3714, 3710, 3706, 3702, 3697, 3693, 3688, 3683, 3677, 3671, 3666, 3662, 3658, 3654, 3646,
    3633, 3612, 3579, 3537,
];

fn parse_battery(feature: u16, bytes: &[u8]) -> Option<Battery> {
    let &[a, b, flags, ..] = bytes else {
        return None;
    };
    let (percent, status) = match feature {
        0x1001 => {
            let mv = u16::from_be_bytes([a, b]);
            if mv == 0 {
                return None;
            }
            let status = match flags & 0x87 {
                0x80 => Status::Charging,
                0x81 => Status::Full,
                0x82..=0x87 => Status::Other,
                _ => Status::Discharging,
            };
            (100 - MV.partition_point(|&v| v >= mv) as u8, status)
        }
        0x1000 | 0x1004 if a <= 100 => (
            a,
            match flags {
                0 => Status::Discharging,
                1 | 2 => Status::Charging,
                3 => Status::Full,
                4 if feature == 0x1000 => Status::Charging,
                _ => Status::Other,
            },
        ),
        _ => return None,
    };
    Some(Battery { percent, status })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub id: String,
    pub name: String,
    pub kind: u8,
    pub battery: Option<Battery>,
    // Display only. The worker and LED logic only consume fresh battery reports.
    pub last_percent: Option<u8>,
}

pub struct Device {
    pub info: Info,
    pub slot: u8,
    battery_id: u16,
    battery_index: u8,
    led: Result<Option<Led>, String>,
    pub applied: Option<Light>,
}

struct Led {
    index: u8,
    rgb: bool,
    readable: bool,
    zones: Vec<Zone>,
}
#[derive(Default)]
struct Zone {
    number: u8,
    off: Option<u8>,
    solid: Option<u8>,
}

impl Zone {
    fn command(&self, light: Light, rgb: bool) -> Option<[u8; 16]> {
        let (effect, color) = match light {
            Light::Off => (self.off.or(self.solid)?, [0; 3]),
            Light::Rgb(c) => (self.solid?, c),
        };
        let mut data = [0; 16];
        data[0] = self.number;
        data[1] = effect;
        data[2..5].copy_from_slice(&color);
        if rgb {
            data[12] = 1;
        } else if light != Light::Off {
            data[5] = 1;
        }
        Some(data)
    }
}

pub struct Link {
    pub port: Port,
    pub changed: bool,
    pub broken: bool,
    stopping: Arc<AtomicBool>,
    nonce: u8,
    software_id: u8,
}

fn valid(report: &[u8]) -> bool {
    matches!(
        (report.first(), report.len()),
        (Some(0x10), 7) | (Some(0x11), 20)
    )
}

fn reply(req: &[u8; 20], frame: &[u8]) -> Option<Result<Vec<u8>, String>> {
    if !valid(frame) || frame[1] != req[1] {
        return None;
    }
    if frame[2] == 0x8f && frame[3..5] == req[2..4] || frame[2] == 0xff && frame[4..6] == req[2..4]
    {
        let code = frame[if frame[2] == 0x8f { 5 } else { 6 }];
        return Some(Err(format!(
            "HID++ error=0x{code:02X} response={}",
            hex(frame)
        )));
    }
    (frame[2..4] == req[2..4]).then(|| Ok(frame[4..].to_vec()))
}

impl Link {
    pub fn new(port: Port, stopping: Arc<AtomicBool>) -> Self {
        Self {
            port,
            changed: false,
            broken: false,
            stopping,
            nonce: 0x55,
            software_id: 0xd,
        }
    }

    pub fn read(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        match self.port.receive(timeout) {
            Ok(Some(r)) if valid(&r) => {
                if r[0] == 0x10 && r[2] == 0x41 {
                    self.changed = true;
                }
                Ok(Some(r))
            }
            Ok(Some(r)) => Err(format!(
                "invalid HID report length={} data={}",
                r.len(),
                hex(&r)
            )),
            Ok(None) => Ok(None),
            Err(e) => {
                self.broken = true;
                Err(format!("HID read failed: {e}"))
            }
        }
    }

    // A missing feature or unused receiver slot is normal during discovery.
    fn request(&mut self, slot: u8, index: u8, function: u8, params: &[u8]) -> Option<Vec<u8>> {
        self.exchange(slot, index, function, params).ok()
    }

    // Only one request per receiver can be in flight. Match both report sizes
    // and reject error frames, unrelated clients and late replies.
    fn exchange(
        &mut self,
        slot: u8,
        index: u8,
        function: u8,
        params: &[u8],
    ) -> Result<Vec<u8>, String> {
        self.exchange_wait(slot, index, function, params, 500)
    }

    fn exchange_wait(
        &mut self,
        slot: u8,
        index: u8,
        function: u8,
        params: &[u8],
        ms: u64,
    ) -> Result<Vec<u8>, String> {
        if self.stopping.load(Ordering::Relaxed) {
            return Err("shutting down".into());
        }
        if self.broken {
            return Err("receiver disconnected".into());
        }
        if params.len() > 16 {
            return Err("oversized HID++ request".into());
        }
        let long = params.len() > 3;
        let mut req = [0; 20];
        req[..4].copy_from_slice(&[
            if long { 0x11 } else { 0x10 },
            slot,
            index,
            (function << 4) | self.software_id,
        ]);
        req[4..4 + params.len()].copy_from_slice(params);
        let command = || format!("slot={slot} index=0x{index:02X} function=0x{function:X}");
        if let Err(e) = self.port.send(&req[..if long { 20 } else { 7 }]) {
            self.broken = true;
            return Err(format!("{} HID write failed: {e}", command()));
        }
        let until = Instant::now() + Duration::from_millis(ms);
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            // A sleeping receiver can reply late. Keep the same request outstanding
            // while checking for shutdown between bounded waits.
            if self.stopping.load(Ordering::Relaxed) {
                return Err("shutting down".into());
            }
            let Some(frame) = self
                .read(left.min(Duration::from_millis(500)))
                .map_err(|e| format!("{} {e}", command()))?
            else {
                continue;
            };
            if let Some(result) = reply(&req, &frame) {
                return result.map_err(|reason| format!("{} {reason}", command()));
            }
        }
        self.software_id = if self.software_id == 0xf {
            0xb
        } else {
            self.software_id + 1
        };
        Err(format!("{} timed out after {ms} ms", command()))
    }

    fn ping(&mut self, slot: u8) -> bool {
        self.nonce = self.nonce.wrapping_add(1);
        let token = self.nonce;
        self.exchange_wait(slot, 0, 1, &[0, 0, token], 1200)
            .is_ok_and(|r| r[2] == token)
    }
    fn feature(&mut self, slot: u8, id: u16) -> Option<u8> {
        let index = self.request(slot, 0, 0, &id.to_be_bytes())?[0];
        (index != 0 && index != 0xff).then_some(index)
    }
    fn identifier(&mut self, slot: u8) -> Option<String> {
        let index = self.feature(slot, 3)?;
        let data = self.request(slot, index, 0, &[])?;
        if *data.get(14)? & 1 != 0 {
            let serial = self.request(slot, index, 2, &[])?;
            return Some(hex(serial.get(..11)?));
        }
        Some(format!(
            "{}-{}",
            hex(data.get(1..5)?),
            hex(data.get(7..12)?)
        ))
    }

    pub fn discover(&mut self) -> Vec<Device> {
        let mut devices = vec![];
        for slot in [0xff, 1, 2, 3, 4, 5, 6] {
            if self.ping(slot) {
                let Some(device) = self.init(slot) else {
                    if !self.stopping.load(Ordering::Relaxed) {
                        diagnostics::error(&format!(
                            "Battery discovery slot={slot}: device did not return name or a supported battery feature"
                        ));
                    }
                    continue;
                };
                devices.push(device);
                if slot == 0xff {
                    break;
                }
            }
        }
        devices
    }
    fn init(&mut self, slot: u8) -> Option<Device> {
        let index = self.feature(slot, 5)?;
        let len = self.request(slot, index, 0, &[])?[0] as usize;
        let mut bytes = Vec::with_capacity(len);
        while bytes.len() < len {
            bytes.extend(self.request(slot, index, 1, &[bytes.len() as u8])?);
        }
        let name = String::from_utf8_lossy(&bytes[..len])
            .trim_end_matches('\0')
            .to_owned();
        if name.is_empty() {
            return None;
        }
        let kind = self.request(slot, index, 2, &[])?[0];
        let id = self
            .identifier(slot)
            .unwrap_or_else(|| format!("{:032X}-{slot}", self.port.key));
        let (battery_id, battery_index) =
            [0x1004u16, 0x1000, 0x1001].into_iter().find_map(|f| {
                match self.exchange(slot, 0, 0, &f.to_be_bytes()) {
                    Ok(r) if r[0] != 0 && r[0] != 0xff => Some((f, r[0])),
                    Ok(_) => None,
                    Err(e) => {
                        if !self.stopping.load(Ordering::Relaxed) {
                            diagnostics::error(&format!(
                                "Battery discovery device={name:?} feature=0x{f:04X} {e}"
                            ));
                        }
                        None
                    }
                }
            })?;
        let led = self.led(slot);
        Some(Device {
            slot,
            info: Info {
                id,
                name,
                kind,
                battery: None,
                last_percent: None,
            },
            battery_id,
            battery_index,
            led,
            applied: None,
        })
    }

    fn led(&mut self, slot: u8) -> Result<Option<Led>, String> {
        let mut failure = None;
        for (id, rgb) in [(0x8071u16, true), (0x8070, false)] {
            let result = self
                .exchange(slot, 0, 0, &id.to_be_bytes())
                .and_then(|r| match r[0] {
                    0 => Ok(None),
                    0xff => Err("invalid feature index".into()),
                    index => self.led_zones(slot, index, rgb).map(Some),
                });
            match result {
                Ok(Some(led)) => return Ok(Some(led)),
                Ok(None) => {}
                Err(e) => failure = Some(format!("feature=0x{id:04X} {e}")),
            }
        }
        match failure {
            Some(e) => Err(e),
            None => Ok(None),
        }
    }

    fn led_zones(&mut self, slot: u8, index: u8, rgb: bool) -> Result<Led, String> {
        let mut query = [0; 16];
        if rgb {
            query[..2].fill(0xff);
        }
        let info = self
            .exchange(slot, index, 0, &query[..3])
            .or_else(|_| self.exchange(slot, index, 0, &query))?;
        let count = info[if rgb { 2 } else { 0 }];
        let mut zones = vec![];
        for number in 0..count.min(32) {
            let z = self
                .exchange(slot, index, if rgb { 0 } else { 1 }, &[number, 0xff])
                .map_err(|e| format!("zone={number} {e}"))?;
            let mut zone = Zone {
                number,
                ..Default::default()
            };
            let effects = *z
                .get(if rgb { 4 } else { 3 })
                .ok_or_else(|| format!("short zone={number} response={}", hex(&z)))?;
            for i in 0..effects.min(32) {
                let e = self
                    .exchange(slot, index, if rgb { 0 } else { 2 }, &[number, i])
                    .map_err(|e| format!("zone={number} effect={i} {e}"))?;
                let lo = *e.get(3).ok_or_else(|| {
                    format!("short zone={number} effect={i} response={}", hex(&e))
                })?;
                match u16::from_be_bytes([e[2], lo]) {
                    0 => zone.off = Some(i),
                    1 => zone.solid = Some(i),
                    _ => {}
                }
                if zone.solid.is_some() && zone.off.is_some() {
                    break;
                }
            }
            if zone.solid.is_some() || zone.off.is_some() {
                zones.push(zone);
            }
        }
        if zones.is_empty() {
            return Err(format!(
                "index=0x{index:02X} no controllable zones out of {count}"
            ));
        }
        // Only COLOR_LED_EFFECTS exposes getZoneEffect, gated by capability bit 0.
        let readable = !rgb && info.get(4).is_some_and(|flags| flags & 1 != 0);
        Ok(Led {
            index,
            rgb,
            readable,
            zones,
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02X}");
    }
    out
}

fn decode(feature: u16, data: &[u8]) -> Result<Battery, String> {
    parse_battery(feature, data).ok_or_else(|| format!("invalid battery response={}", hex(data)))
}

impl Device {
    pub fn poll(&mut self, link: &mut Link) -> Result<Battery, String> {
        let result = link
            .exchange_wait(
                self.slot,
                self.battery_index,
                u8::from(self.battery_id == 0x1004),
                &[],
                2000,
            )
            .and_then(|data| decode(self.battery_id, &data))
            .map_err(|e| format!("feature=0x{:04X} {e}", self.battery_id));
        self.info.battery = result.as_ref().ok().copied();
        if result.is_err() {
            self.applied = None;
        }
        result
    }
    pub fn battery_event(&self, report: &[u8]) -> bool {
        valid(report)
            && report[1] == self.slot
            && report[2] == self.battery_index
            && report[3] & 15 == 0
    }

    pub fn apply(&mut self, link: &mut Link, light: Light) -> Result<(), String> {
        if self.led.is_err() {
            self.led = link.led(self.slot);
        }
        let slot = self.slot;
        self.apply_with(light, |index, function, params| {
            link.exchange(slot, index, function, params)
        })
    }

    pub fn supports_led(&self) -> bool {
        !matches!(self.led, Ok(None))
    }

    fn apply_with(
        &mut self,
        light: Light,
        mut send: impl FnMut(u8, u8, &[u8]) -> Result<Vec<u8>, String>,
    ) -> Result<(), String> {
        let led = self
            .led
            .as_ref()
            .map_err(|e| format!("discovery {e}"))?
            .as_ref()
            .ok_or("no compatible LED feature")?;
        if self.applied == Some(light) {
            return Ok(());
        }
        self.applied = None;
        if led.rgb {
            let control = send(led.index, 5, &[1, 3, 4])
                .map_err(|e| format!("feature=0x8071 RGB control {e}"))?;
            if !matches!(control.as_slice(),[1,flags,..] if flags&1!=0) {
                return Err(format!(
                    "feature=0x8071 RGB control not granted response={}",
                    hex(&control)
                ));
            }
        }
        let feature = if led.rgb { 0x8071 } else { 0x8070 };
        for zone in &led.zones {
            let data = zone.command(light, led.rgb).ok_or_else(|| {
                format!(
                    "feature=0x{feature:04X} zone={} does not support requested effect",
                    zone.number
                )
            })?;
            send(led.index, if led.rgb { 1 } else { 3 }, &data).map_err(|e| {
                format!(
                    "feature=0x{feature:04X} zone={} effect={} {e}",
                    zone.number, data[1]
                )
            })?;
            if led.readable {
                let actual = send(led.index, 0xe, &[zone.number])
                    .map_err(|e| format!("feature=0x8070 zone={} readback {e}", zone.number))?;
                let expected = &data[..if Some(data[1]) == zone.off { 2 } else { 5 }];
                if !actual.starts_with(expected) {
                    return Err(format!(
                        "feature=0x8070 zone={} readback mismatch expected={} actual={}",
                        zone.number,
                        hex(expected),
                        hex(&actual)
                    ));
                }
            }
        }
        self.applied = Some(light);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_errors_are_distinguishable_from_timeouts() {
        let mut req = [0; 20];
        req[..4].copy_from_slice(&[0x10, 1, 7, 0x1d]);
        let bad = [0x10, 1, 0xff, 0xff, 7, 0x1d, 0x09];
        let error = reply(&req, &bad).unwrap().unwrap_err();
        assert!(error.contains("error=0x09") && error.contains("1001FFFF071D09"));
        assert!(
            reply(&req, &[0x10, 1, 0x8f, 7, 0x1d, 2, 0])
                .unwrap()
                .unwrap_err()
                .contains("error=0x02")
        );
        req[1] = 2;
        assert!(reply(&req, &bad).is_none());
        assert!(decode(0x1004, &[255, 0, 0]).unwrap_err().contains("FF0000"));
    }
    #[test]
    fn led_commands_retry_and_then_stay_idle() {
        let mut d = Device {
            info: Info {
                id: "test".into(),
                last_percent: None,
                name: "Mouse".into(),
                kind: 3,
                battery: None,
            },
            slot: 1,
            battery_id: 0x1004,
            battery_index: 7,
            applied: None,
            led: Ok(Some(Led {
                index: 10,
                rgb: true,
                readable: false,
                zones: vec![Zone {
                    number: 0,
                    solid: Some(1),
                    off: Some(0),
                }],
            })),
        };
        let dim = Light::Rgb([128; 3]);
        let failed = d
            .apply_with(dim, |_, function, _| {
                if function == 5 {
                    Ok(vec![1, 3, 4])
                } else {
                    Err("timed out".into())
                }
            })
            .unwrap_err();
        assert!(failed.contains("zone=0 effect=1 timed out"));
        assert_eq!(d.applied, None);
        let mut packets = vec![];
        d.apply_with(dim, |i, f, p| {
            packets.push((i, f, p.to_vec()));
            Ok(p.to_vec())
        })
        .unwrap();
        assert_eq!(packets.len(), 2);
        assert_eq!(packets[0], (10, 5, vec![1, 3, 4]));
        assert_eq!(
            packets[1],
            (
                10,
                1,
                vec![0, 1, 128, 128, 128, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]
            )
        );
        d.apply_with(dim, |_, _, _| panic!("repeated unchanged lighting"))
            .unwrap();
        d.apply_with(Light::Off, |_, _, p| Ok(p.to_vec())).unwrap();
        assert_eq!(d.applied, Some(Light::Off));
        assert!(
            d.apply_with(dim, |_, _, _| Ok(vec![1, 0, 4]))
                .unwrap_err()
                .contains("not granted")
        );
        let led = d.led.as_mut().unwrap().as_mut().unwrap();
        led.rgb = false;
        led.readable = true;
        let mismatch = d
            .apply_with(dim, |_, _, _| Ok(vec![0, 1, 0, 0, 0]))
            .unwrap_err();
        assert!(mismatch.contains("readback mismatch"));
        assert_eq!(d.applied, None);
        d.apply_with(dim, |_, _, _| Ok(vec![0, 1, 128, 128, 128]))
            .unwrap();
        assert_eq!(d.applied, Some(dim));
    }
    #[test]
    fn short_and_invalid_reports() {
        for n in 0..20 {
            let bytes = vec![0x11; n];
            assert!(!valid(&bytes));
        }
        assert!(parse_battery(0x1004, &[45, 0]).is_none());
        assert!(parse_battery(0x1000, &[101, 0, 0]).is_none());
    }
    #[test]
    fn battery_formats() {
        assert_eq!(parse_battery(0x1004, &[29, 0, 0]).unwrap().percent, 29);
        assert_eq!(
            parse_battery(0x1000, &[29, 0, 4]).unwrap().status,
            Status::Charging
        );
        assert_eq!(
            parse_battery(0x1001, &[0x10, 0x60, 0x81]),
            Some(Battery {
                percent: 100,
                status: Status::Full
            })
        );
        assert_eq!(parse_battery(0x1001, &[0x0d, 0xd1, 0]).unwrap().percent, 0);
    }
    #[test]
    fn modes_and_warnings() {
        let mut b = Battery {
            percent: 10,
            status: Status::Discharging,
        };
        assert!(b.low(10));
        assert_eq!(b.light(Mode::Dynamic, 10), Light::Rgb([128, 0, 0]));
        assert_eq!(b.light(Mode::LowBattery, 10), Light::Rgb([255, 0, 0]));
        b.status = Status::Charging;
        assert!(!b.low(10));
        assert_eq!(b.light(Mode::LowBattery, 10), Light::Rgb([128; 3]));
        b.percent = 100;
        assert_eq!(b.light(Mode::Dynamic, 10), Light::Rgb([0, 255, 0]));
        assert_eq!(b.light(Mode::Off, 10), Light::Off);
        assert_eq!(b.light(Mode::White, 10), Light::Rgb([255; 3]));
        assert_eq!(b.light(Mode::Grey, 10), Light::Rgb([128; 3]));
    }
    #[test]
    fn zone_packets() {
        let zone = Zone {
            number: 2,
            solid: Some(3),
            off: None,
        };
        let off = zone.command(Light::Off, true).unwrap();
        assert_eq!(&off[..5], &[2, 3, 0, 0, 0]);
        assert_eq!(off[12], 1);
        let legacy = zone.command(Light::Rgb([128, 0, 0]), false).unwrap();
        assert_eq!(&legacy[..6], &[2, 3, 128, 0, 0, 1]);
    }
    #[test]
    #[ignore = "reads a real Logitech device, without setting LEDs"]
    fn read_device() {
        let mut found = false;
        for port in crate::hid::enumerate().unwrap() {
            let mut link = Link::new(port, Arc::default());
            for mut device in link.discover() {
                let ok = device.poll(&mut link);
                println!(
                    "{} {:?}, {} LED zones",
                    device.info.name,
                    device.info.battery,
                    device
                        .led
                        .as_ref()
                        .unwrap()
                        .as_ref()
                        .map_or(0, |l| l.zones.len())
                );
                found |= ok.is_ok();
            }
        }
        assert!(found, "no battery returned");
    }
}
