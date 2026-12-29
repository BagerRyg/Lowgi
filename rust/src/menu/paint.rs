use super::{Rect, Scale};
use crate::hid::wide;
use std::{io, ptr::null_mut};
use windows_sys::{
    Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*},
    core::w,
};

pub(super) struct Palette {
    pub bg: u32,
    pub text: u32,
    pub border: u32,
    pub hover: u32,
    pub pressed: u32,
    pub danger: u32,
    pub danger_down: u32,
    pub button: u32,
    pub accent: u32,
    pub title: u32,
    pub secondary: u32,
}
impl Palette {
    pub fn new(light: bool) -> Self {
        if light {
            Self {
                bg: 0xffffff,
                text: 0x111827,
                border: 0xb8c2cc,
                hover: 0xe9eef5,
                pressed: 0xdde5ef,
                danger: 0xf3d0d0,
                danger_down: 0xe8b8b8,
                button: 0xeef2f7,
                accent: 0x0969da,
                title: 0xf3f4f6,
                secondary: 0x475569,
            }
        } else {
            Self {
                bg: 0x0d1117,
                text: 0xf0f6fc,
                border: 0x30363d,
                hover: 0x2d333b,
                pressed: 0x3a424d,
                danger: 0x7f1d1d,
                danger_down: 0x991b1b,
                button: 0x21262d,
                accent: 0x58a6ff,
                title: 0x161b22,
                secondary: 0xb7c2d0,
            }
        }
    }
}

fn font(size: i32, bold: bool, underline: bool) -> HFONT {
    unsafe {
        CreateFontW(
            -size,
            0,
            0,
            0,
            if bold { FW_SEMIBOLD } else { FW_NORMAL } as i32,
            0,
            underline.into(),
            0,
            DEFAULT_CHARSET.into(),
            0,
            0,
            ANTIALIASED_QUALITY.into(),
            0,
            w!("Segoe UI"),
        )
    }
}

fn with_font<T>(scale: Scale, size: i32, draw: impl FnOnce(HDC) -> T) -> T {
    unsafe {
        let dc = GetDC(null_mut());
        let f = font(scale.px(size), false, false);
        let old = SelectObject(dc, f);
        let result = draw(dc);
        SelectObject(dc, old);
        DeleteObject(f);
        ReleaseDC(null_mut(), dc);
        result
    }
}

pub(super) fn measure<'a>(scale: Scale, size: i32, labels: impl Iterator<Item = &'a str>) -> i32 {
    with_font(scale, size, |dc| unsafe {
        let mut extent = SIZE::default();
        labels
            .map(|s| {
                let text = wide(s);
                GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32 - 1, &mut extent);
                extent.cx
            })
            .max()
            .unwrap_or_default()
    })
}

pub(super) fn paragraph_height(scale: Scale, text: &str, width: i32) -> i32 {
    with_font(scale, 14, |dc| unsafe {
        let mut r = RECT {
            right: width,
            ..Default::default()
        };
        DrawTextW(
            dc,
            wide(text).as_ptr(),
            -1,
            &mut r,
            DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT,
        );
        r.bottom.clamp(scale.px(19), scale.px(180))
    })
}

// One tightly bounded surface for all open panels. Only rounded corners and
// the small theme icons need antialiasing. Text uses Windows font rendering.
pub(super) struct Canvas {
    pub bounds: Rect,
    pub scale: Scale,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pixels: *mut u32,
    fonts: Vec<((i32, bool, bool), HFONT)>,
}
impl Canvas {
    pub fn new(bounds: Rect, scale: Scale) -> io::Result<Self> {
        let Rect { x, y, w, h } = bounds;
        if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > 16_777_216 {
            return Err(io::Error::other("Invalid popup dimensions"));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                let e = io::Error::last_os_error();
                DeleteDC(dc);
                return Err(e);
            }
            let old = SelectObject(dc, bitmap);
            SetViewportOrgEx(dc, -x, -y, null_mut());
            SetBkMode(dc, TRANSPARENT as i32);
            let pixels = bits.cast::<u32>();
            pixels.write_bytes(0, (w * h) as usize);
            Ok(Self {
                bounds,
                scale,
                dc,
                bitmap,
                old,
                pixels,
                fonts: vec![],
            })
        }
    }
    pub(super) fn buffer(&mut self) -> &mut [u32] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.pixels, (self.bounds.w * self.bounds.h) as usize)
        }
    }
    pub fn fill(&mut self, r: Rect, radius: i32, color: u32) {
        let bounds = self.bounds;
        let x = r.x - bounds.x;
        let y = r.y - bounds.y;
        if x < 0 || y < 0 || r.w <= 0 || r.h <= 0 || x + r.w > bounds.w || y + r.h > bounds.h {
            return;
        }
        let rad = radius.min(r.w / 2).min(r.h / 2).max(0);
        let solid = 0xff000000 | color;
        let pixels = self.buffer();
        for row in 0..r.h {
            let at = ((row + y) * bounds.w + x) as usize;
            let line = &mut pixels[at..at + r.w as usize];
            let dy = rad - row.min(r.h - 1 - row);
            if dy <= 0 {
                line.fill(solid);
                continue;
            }
            line[rad as usize..(r.w - rad) as usize].fill(solid);
            let dy = dy as f32 - 0.5;
            for i in 0..rad {
                let dx = (rad - i) as f32 - 0.5;
                let coverage = (rad as f32 + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0., 1.);
                let alpha = (coverage * 256.).round() as u32;
                for col in [i, r.w - 1 - i] {
                    let p = &mut line[col as usize];
                    *p = blend(*p, solid, alpha);
                }
            }
        }
    }
    pub fn text(&mut self, r: Rect, text: &str, size: i32, color: u32, center: bool, link: bool) {
        let flags = DT_SINGLELINE | DT_VCENTER | if center { DT_CENTER } else { 0 };
        self.draw_text(r, text, size, color, flags, link);
    }
    pub fn paragraph(&mut self, r: Rect, text: &str, color: u32) {
        self.draw_text(r, text, 14, color, DT_WORDBREAK, false);
    }
    fn draw_text(&mut self, r: Rect, text: &str, size: i32, color: u32, flags: u32, link: bool) {
        let key = (size, size == 17 || size == 18, link);
        let hf = match self.fonts.iter().find(|f| f.0 == key) {
            Some(f) => f.1,
            None => {
                let f = font(self.scale.px(size), key.1, link);
                self.fonts.push((key, f));
                f
            }
        };
        let mut rect = RECT {
            left: r.x,
            top: r.y,
            right: r.x + r.w,
            bottom: r.y + r.h,
        };
        let flags = flags | DT_NOPREFIX | DT_END_ELLIPSIS;
        unsafe {
            let prev = SelectObject(self.dc, hf);
            SetTextColor(self.dc, color.swap_bytes() >> 8);
            DrawTextW(self.dc, wide(text).as_ptr(), -1, &mut rect, flags);
            SelectObject(self.dc, prev);
        }
    }

    pub fn theme_icon(&mut self, r: Rect, sun: bool, color: u32) {
        let bounds = self.bounds;
        if r.x < bounds.x
            || r.y < bounds.y
            || r.x + r.w > bounds.x + bounds.w
            || r.y + r.h > bounds.y + bounds.h
        {
            return;
        }
        let size = self.scale.px(if sun { 15 } else { 14 }) as f32;
        let pixels = self.buffer();
        for y in 0..r.h {
            for x in 0..r.w {
                let mut n = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let coord = |p: i32, s: i32, span: i32| {
                            (p as f32 + (s as f32 + 0.5) / 4. - span as f32 / 2.) * 24. / size
                        };
                        let a = coord(x, sx, r.w);
                        let b = coord(y, sy, r.h);
                        let inside = if sun {
                            let u = a.abs().max(b.abs());
                            let v = a.abs().min(b.abs());
                            let ray = |x: f32, y: f32| (x - x.clamp(8., 11.)).powi(2) + y * y <= 1.;
                            let k = std::f32::consts::FRAC_1_SQRT_2;
                            a * a + b * b <= 16. || ray(u, v) || ray((u + v) * k, (u - v) * k)
                        } else {
                            (a - 0.9).powi(2) + b * b <= 100.
                                && (a - 5.8).powi(2) + (b + 1.6).powi(2) > 73.
                        };
                        if inside {
                            n += 16;
                        }
                    }
                }
                let p =
                    &mut pixels[((r.y + y - bounds.y) * bounds.w + r.x + x - bounds.x) as usize];
                *p = blend(*p, 0xff000000 | color, n);
            }
        }
    }
    pub fn finish(&mut self) {
        // GDI may clear the alpha byte of text pixels. Restore it only on
        // painted pixels, leaving the space between flyouts transparent.
        for p in self.buffer() {
            if *p != 0 && *p >> 24 == 0 {
                *p |= 0xff000000;
            }
        }
    }
    pub fn present(&mut self, hwnd: HWND) -> io::Result<()> {
        self.finish();
        let Rect { x, y, w, h } = self.bounds;
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            BlendFlags: 0,
        };
        unsafe {
            SetViewportOrgEx(self.dc, 0, 0, null_mut());
            if UpdateLayeredWindow(
                hwnd,
                null_mut(),
                &POINT { x, y },
                &SIZE { cx: w, cy: h },
                self.dc,
                &POINT::default(),
                0,
                &blend,
                ULW_ALPHA,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn preview(&mut self, name: &str) {
        self.finish();
        let Rect { w, h, .. } = self.bounds;
        let mut buf = Vec::with_capacity((w * h * 4) as usize);
        for p in self.buffer() {
            let [a, r, g, b] = p.to_be_bytes();
            let unpremultiply = |v: u8| (v as u32 * 255 / u32::from(a.max(1))).min(255) as u8;
            buf.extend_from_slice(&[unpremultiply(r), unpremultiply(g), unpremultiply(b), a]);
        }
        let mut png = png::Encoder::new(
            std::fs::File::create(format!("target/{name}.png")).unwrap(),
            w as u32,
            h as u32,
        );
        png.set_color(png::ColorType::Rgba);
        png.set_depth(png::BitDepth::Eight);
        png.write_header().unwrap().write_image_data(&buf).unwrap();
    }
}

fn blend(a: u32, b: u32, amount: u32) -> u32 {
    let pair = |a: u32, b: u32| {
        (((a & 0xff00ff) * (256 - amount) + (b & 0xff00ff) * amount) >> 8) & 0xff00ff
    };
    pair(a, b) | (pair(a >> 8, b >> 8) << 8)
}
impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            for (_, f) in &self.fonts {
                DeleteObject(*f);
            }
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}
