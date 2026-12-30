use crate::{
    hid::wide,
    protocol::{Info, Status},
    settings::Settings,
};
use std::ptr::null_mut;
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

pub const TRAY: u32 = WM_APP + 1;
const SIDE: i32 = 32;
const LEN: usize = (SIDE * SIDE * 4) as usize;
type Layer = [u8; LEN];

macro_rules! layer {
    ($name:literal,$light:expr) => {
        if $light {
            include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".bgra"))
        } else {
            include_bytes!(concat!(env!("OUT_DIR"), "/", $name, "_dark.bgra"))
        }
    };
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".bgra"))
    };
}

fn compose(pixels: &mut [u8], kind: u8, battery: Option<crate::protocol::Battery>, light: bool) {
    let indicator: &Layer = match battery {
        None => &[0; LEN],
        Some(b) if b.status == Status::Charging => layer!("Charging", light),
        Some(b) if b.percent < 10 => layer!("Indicator_10"),
        Some(b) if b.percent < 50 => layer!("Indicator_30"),
        Some(b) if b.percent < 85 => layer!("Indicator_50"),
        _ => layer!("Indicator_100"),
    };
    let icon: &Layer = match kind {
        0 => layer!("Keyboard", light),
        8 => layer!("Headset", light),
        _ => layer!("Mouse", light),
    };
    pixels.copy_from_slice(indicator);
    for layer in [layer!("Battery", light), icon] {
        for (src, dst) in layer
            .as_chunks::<4>()
            .0
            .iter()
            .zip(pixels.as_chunks_mut::<4>().0)
        {
            let inverse = 255 - u16::from(src[3]);
            for i in 0..4 {
                dst[i] = src[i].saturating_add(((u16::from(dst[i]) * inverse + 127) / 255) as u8);
            }
        }
    }
}

fn number(dc: HDC, text: &str) {
    let size = match text.len() {
        3 => -19,
        2 => -30,
        _ => -40,
    };
    unsafe {
        let font = CreateFontW(
            size,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            0,
            0,
            ANTIALIASED_QUALITY.into(),
            0,
            w!("Segoe UI"),
        );
        let old = SelectObject(dc, font);
        SetTextColor(dc, 0xffffff);
        SetBkColor(dc, 0);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: SIDE,
            bottom: SIDE,
        };
        DrawTextW(
            dc,
            wide(text).as_ptr(),
            -1,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_NOCLIP,
        );
        SelectObject(dc, old);
        DeleteObject(font);
        GdiFlush();
    }
}

fn icon(device: Option<&Info>, settings: &Settings) -> HICON {
    let b = device.and_then(|d| d.battery);
    let header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIDE,
            biHeight: -SIDE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut bits = null_mut();
        let dib = CreateDIBSection(
            null_mut(),
            &header,
            DIB_RGB_COLORS,
            &mut bits,
            null_mut(),
            0,
        );
        if dib.is_null() {
            return null_mut();
        }
        std::ptr::write_bytes(bits.cast::<u8>(), 0, LEN);
        if settings.numeric {
            let cached = device.and_then(|d| d.last_percent);
            let text = b.map(|b| b.percent).or(cached).map_or_else(
                || if device.is_some() { "–" } else { "?" }.to_owned(),
                |percent| percent.to_string(),
            );
            let dc = CreateCompatibleDC(null_mut());
            let old = SelectObject(dc, dib);
            number(dc, &text);
            SelectObject(dc, old);
            DeleteDC(dc);
            let color: [u8; 3] = match b {
                Some(b) if b.status == Status::Charging => [101, 247, 34],
                Some(b) if b.low(settings.threshold) => [11, 158, 245],
                None if device.is_some() => [145; 3],
                _ if settings.light => [17; 3],
                _ => [238; 3],
            };
            for pixel in std::slice::from_raw_parts_mut(bits.cast::<u8>(), LEN)
                .as_chunks_mut::<4>()
                .0
            {
                let alpha = pixel[1];
                for i in 0..3 {
                    pixel[i] = (u16::from(alpha) * u16::from(color[i]) / 255) as u8;
                }
                pixel[3] = alpha;
            }
        } else {
            compose(
                std::slice::from_raw_parts_mut(bits.cast::<u8>(), LEN),
                device.map_or(3, |d| d.kind),
                b.or_else(|| {
                    device?
                        .last_percent
                        .map(|percent| crate::protocol::Battery {
                            percent,
                            status: Status::Other,
                        })
                }),
                settings.light,
            );
        }
        let mask = CreateBitmap(SIDE, SIDE, 1, 1, [0u8; 128].as_ptr().cast());
        let h = CreateIconIndirect(&ICONINFO {
            fIcon: 1,
            hbmMask: mask,
            hbmColor: dib,
            ..Default::default()
        });
        DeleteObject(mask);
        DeleteObject(dib);
        h
    }
}

pub fn label(d: &Info) -> String {
    match d.battery {
        Some(b) => format!(
            "{}, {}%{}",
            d.name,
            b.percent,
            match b.status {
                Status::Charging => " (Charging)",
                Status::Full => " (full)",
                _ => "",
            }
        ),
        None => match d.last_percent {
            Some(p) => format!("{}, last reading {p}% (retrying)", d.name),
            None => format!("{}, checking battery…", d.name),
        },
    }
}
fn copy_text(buf: &mut [u16], s: &str) {
    let n = buf.len() - 1;
    for (out, c) in buf[..n].iter_mut().zip(s.encode_utf16()) {
        *out = c;
    }
}

fn data(hwnd: HWND, id: u32) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: id,
        ..Default::default()
    }
}

pub fn update(hwnd: HWND, id: u32, d: Option<&Info>, settings: &Settings) -> bool {
    let mut ni = data(hwnd, id);
    ni.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
    ni.uCallbackMessage = TRAY;
    // Clear the shell's stock tooltip in dark mode, including on theme changes.
    if settings.light {
        copy_text(
            &mut ni.szTip,
            &d.map_or_else(|| "Lowgi • Select a device".into(), label),
        );
    }
    ni.hIcon = icon(d, settings);
    if ni.hIcon.is_null() {
        return false;
    }
    unsafe {
        let mut ok = Shell_NotifyIconW(NIM_MODIFY, &ni) != 0;
        if !ok && Shell_NotifyIconW(NIM_ADD, &ni) != 0 {
            ni.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            if Shell_NotifyIconW(NIM_SETVERSION, &ni) == 0 {
                crate::diagnostics::error("Custom tray tooltips unavailable.");
            }
            ok = true;
        }
        DestroyIcon(ni.hIcon);
        ok
    }
}
pub fn remove(hwnd: HWND, id: u32) {
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &data(hwnd, id));
    }
}
pub fn warn(hwnd: HWND, id: u32, title: &str, text: &str) {
    let mut ni = data(hwnd, id);
    ni.uFlags = NIF_INFO;
    ni.dwInfoFlags = NIIF_WARNING;
    copy_text(&mut ni.szInfoTitle, title);
    copy_text(&mut ni.szInfo, text);
    unsafe {
        if Shell_NotifyIconW(NIM_MODIFY, &ni) == 0 {
            crate::diagnostics::error(&format!("Tray notification failed: {title}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_icon_styles() {
        let mut s = Settings::default();
        for light in [true, false] {
            s.light = light;
            for numeric in [true, false] {
                s.numeric = numeric;
                for percent in [1, 28, 100] {
                    let d = Info {
                        id: "test".into(),
                        last_percent: None,
                        name: "Mouse".into(),
                        kind: 3,
                        battery: Some(crate::protocol::Battery {
                            percent,
                            status: Status::Discharging,
                        }),
                    };
                    let h = icon(Some(&d), &s);
                    assert!(!h.is_null());
                    unsafe {
                        DestroyIcon(h);
                    }
                }
            }
        }
    }
}
