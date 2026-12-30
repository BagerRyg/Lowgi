use crate::{hid::wide, protocol::Mode};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, fs, io, path::PathBuf, ptr::null_mut};
use windows_sys::{
    Win32::{Foundation::ERROR_SUCCESS, System::Registry::*},
    core::w,
};

pub const THRESHOLDS: [u8; 5] = [2, 5, 10, 15, 20];
pub const INTERVALS: [u8; 7] = [1, 3, 5, 10, 15, 30, 60];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub numeric: bool,
    pub warnings: bool,
    pub threshold: u8,
    pub minutes: u8,
    pub mode: Mode,
    pub light: bool,
    pub logging: bool,
    pub selected: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub last_percent: BTreeMap<String, u8>,
    pub auto_select: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            numeric: true,
            warnings: true,
            threshold: 10,
            minutes: 5,
            mode: Mode::Dynamic,
            light: system_light(),
            logging: false,
            selected: BTreeMap::new(),
            last_percent: BTreeMap::new(),
            auto_select: true,
        }
    }
}
fn local() -> PathBuf {
    PathBuf::from(env::var_os("LOCALAPPDATA").unwrap_or_default())
}
pub fn dir() -> PathBuf {
    local().join("Lowgi")
}

impl Settings {
    // A second instance must never create or change the first instance's settings.
    pub fn for_notice() -> Self {
        let dark = || Self {
            light: false,
            ..Self::default()
        };
        match fs::read(dir().join("settings.json")) {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_else(|_| dark()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => legacy().unwrap_or_else(dark),
            Err(_) => dark(),
        }
    }

    pub fn load() -> io::Result<Self> {
        let settings = match fs::read(dir().join("settings.json")) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let s = legacy().unwrap_or_default();
                s.save()?;
                s
            }
            Err(e) => return Err(e),
        };
        Ok(settings.validated())
    }
    fn validated(mut self) -> Self {
        if !THRESHOLDS.contains(&self.threshold) {
            self.threshold = 10;
        }
        if self.minutes <= 10 && !INTERVALS.contains(&self.minutes) {
            self.minutes = 5;
        }
        self.last_percent
            .retain(|id, p| self.selected.contains_key(id) && *p <= 100);
        self
    }
    pub fn save(&self) -> io::Result<()> {
        let dir = dir();
        fs::create_dir_all(&dir)?;
        let tmp = dir.join("settings.json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(tmp, dir.join("settings.json"))
    }
    pub fn log(&self, message: &str) {
        if self.logging {
            crate::diagnostics::debug(message);
        }
    }
}

pub fn legacy() -> Option<Settings> {
    let file = fs::read_dir(local().join("RygTech"))
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("Lowgi_Path_"))
        .flat_map(|e| fs::read_dir(e.path()).into_iter().flatten().flatten())
        .map(|v| v.path().join("user.config"))
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .max_by_key(|(t, _)| *t)?
        .1;
    import(&fs::read_to_string(file).ok()?)
}

fn import(xml: &str) -> Option<Settings> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let root = doc
        .descendants()
        .find(|n| n.has_tag_name("LowgiUI.Properties.Settings"))?;
    let mut s = Settings::default();
    for field in root.children().filter(|n| n.has_tag_name("setting")) {
        let Some(value) = field.children().find(|n| n.has_tag_name("value")) else {
            continue;
        };
        let text = value.text().unwrap_or_default().trim();
        let yes = text.eq_ignore_ascii_case("true");
        match field.attribute("name").unwrap_or_default() {
            "LightTheme" => s.light = yes,
            "NumericDisplay" => s.numeric = yes,
            "LowBatteryWarning" => s.warnings = yes,
            "LowBatteryWarningThreshold" => s.threshold = text.parse().unwrap_or(10),
            "BatteryPollingIntervalMinutes" => s.minutes = text.parse().unwrap_or(5),
            "EnableLogging" => s.logging = yes,
            "LedMode" => s.mode = serde_json::from_value(text.into()).unwrap_or_default(),
            "SelectedDevices" => {
                for id in value
                    .descendants()
                    .filter(|n| n.has_tag_name("string"))
                    .filter_map(|n| n.text())
                    .filter(|id| !id.is_empty())
                {
                    s.selected.insert(id.to_owned(), "Saved device".into());
                }
            }
            _ => {}
        }
    }
    Some(s.validated())
}

fn system_light() -> bool {
    let mut light = 0u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut light as *mut u32).cast(),
            &mut 4,
        );
    }
    light != 0
}

const RUN: *const u16 = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const KEY: *const u16 = w!("LowgiGUI");
fn command() -> io::Result<Vec<u16>> {
    Ok(wide(&format!("\"{}\"", env::current_exe()?.display())))
}
pub fn autostart() -> bool {
    let Ok(expected) = command() else {
        return false;
    };
    let mut value = vec![0u16; expected.len()];
    let mut size = (value.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            KEY,
            RRF_RT_REG_SZ,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut size,
        )
    };
    status == ERROR_SUCCESS && value == expected
}
pub fn set_autostart(enable: bool) -> io::Result<()> {
    let status = unsafe {
        if enable {
            let cmd = command()?;
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN,
                KEY,
                REG_SZ,
                cmd.as_ptr().cast(),
                (cmd.len() * 2) as u32,
            )
        } else if autostart() {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, KEY)
        } else {
            return Ok(());
        }
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keep_custom_long_intervals_and_only_valid_cached_levels() {
        let settings:Settings=serde_json::from_str(r#"{"minutes":22,"selected":{"a":"Mouse","b":"Keyboard"},"last_percent":{"a":99,"b":105,"old":32}}"#).unwrap();
        let settings = settings.validated();
        assert_eq!(settings.minutes, 22);
        assert_eq!(settings.last_percent, BTreeMap::from([("a".into(), 99)]));
    }
    #[test]
    fn import_config() {
        let xml = r#"<LowgiUI.Properties.Settings>
            <setting name="SelectedDevices"><value><ArrayOfString><string/><string>abc</string></ArrayOfString></value></setting>
            <setting name="BatteryPollingIntervalMinutes"><value>3</value></setting>
            <setting name="LedMode"><value>Grey</value></setting>
            <setting name="NumericDisplay"><value>False</value></setting>
            <setting name="LowBatteryWarningThreshold"><value>200</value></setting>
            </LowgiUI.Properties.Settings>"#;
        let s = import(xml).unwrap();
        assert_eq!(s.minutes, 3);
        assert_eq!(s.mode, Mode::Grey);
        assert!(!s.numeric);
        assert_eq!(s.threshold, 10);
        assert_eq!(s.selected.len(), 1);
        assert!(s.selected.contains_key("abc"));
        assert_eq!(
            s,
            serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap()
        );
    }
}
