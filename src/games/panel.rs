use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_METRICS, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint,
    CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    EndPaint, FillRect, PAINTSTRUCT, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GWL_EXSTYLE, GetClientRect, GetWindowLongPtrW, HWND_TOPMOST, LWA_ALPHA,
    RegisterClassW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ULW_ALPHA, UpdateLayeredWindow,
    WNDCLASSW, WNDPROC, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};
use windows_numerics::Vector2;

use crate::config::PanelStyle;

const CLASS: PCWSTR = w!("MoonletGames");

const BACKGROUND: (u32, f32) = (0x101014, 0.93);
const BORDER: (u32, f32) = (0xFFFFFF, 0.14);
const WHITE: u32 = 0xF2F2F2;
const GREY: u32 = 0x9A9AA2;
const GOOD: u32 = 0x7EE0A0;
const MID: u32 = 0xF2D27A;
const BAD: u32 = 0xFC8181;

#[derive(Clone, Debug, PartialEq)]
pub enum Look {
    Panel {
        style: PanelStyle,
        fps: Option<Option<u32>>,
        ping: Option<Option<(u32, bool)>>,
        loss: Option<u32>,
    },
    Hint(String, String),
}

impl Look {
    pub fn is_empty(&self) -> bool {
        matches!(
            self,
            Look::Panel {
                fps: None,
                ping: None,
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Good,
    Mid,
    Bad,
    Unknown,
}

pub fn fps_quality(fps: Option<u32>) -> Quality {
    match fps {
        None => Quality::Unknown,
        Some(f) if f >= 60 => Quality::Good,
        Some(f) if f >= 30 => Quality::Mid,
        Some(_) => Quality::Bad,
    }
}

pub fn loss_quality(loss: u32) -> Quality {
    match loss {
        0 => Quality::Good,
        1..=4 => Quality::Mid,
        _ => Quality::Bad,
    }
}

pub fn ping_quality(ping: Option<(u32, bool)>) -> Quality {
    match ping {
        None => Quality::Unknown,
        Some((ms, _)) if ms <= 60 => Quality::Good,
        Some((ms, _)) if ms <= 120 => Quality::Mid,
        Some(_) => Quality::Bad,
    }
}

fn quality_color(q: Quality) -> u32 {
    match q {
        Quality::Good => GOOD,
        Quality::Mid => MID,
        Quality::Bad => BAD,
        Quality::Unknown => GREY,
    }
}

pub fn px(value: f32, dpi: u32) -> i32 {
    (value * dpi as f32 / 96.0).round() as i32
}

pub fn register(proc_: WNDPROC) {
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return;
        };
        let class = WNDCLASSW {
            lpfnWndProc: proc_,
            hInstance: instance.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Panel,
    Hint,
    Dim,
}

pub fn create(kind: Kind) -> Option<HWND> {
    let mut ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE;
    if kind != Kind::Dim {
        ex |= WS_EX_TRANSPARENT;
    }
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(
            ex,
            CLASS,
            if kind == Kind::Panel {
                super::helper::PANEL_TITLE
            } else {
                w!("Moonlet")
            },
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok()?;
        if kind == Kind::Dim {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 96, LWA_ALPHA);
        }
        Some(hwnd)
    }
}

pub fn paint_dim(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let brush = CreateSolidBrush(COLORREF(0));
        FillRect(dc, &rc, brush);
        let _ = DeleteObject(brush.into());
        let _ = EndPaint(hwnd, &ps);
    }
}

struct Painter {
    _d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    target: ID2D1DCRenderTarget,
    format: Option<(u32, IDWriteTextFormat)>,
    drawn: Vec<(HWND, u32, Look, (i32, i32))>,
}

thread_local! {
    static PAINTER: RefCell<Option<Painter>> = const { RefCell::new(None) };
}

fn new_painter() -> windows::core::Result<Painter> {
    unsafe {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let target = d2d.CreateDCRenderTarget(&props)?;
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        Ok(Painter {
            _d2d: d2d,
            dwrite,
            target,
            format: None,
            drawn: Vec::new(),
        })
    }
}

pub fn release() {
    PAINTER.with(|p| p.borrow_mut().take());
}

fn color(rgb: u32, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 0xFF) as f32 / 255.0,
        g: ((rgb >> 8) & 0xFF) as f32 / 255.0,
        b: (rgb & 0xFF) as f32 / 255.0,
        a: alpha,
    }
}

enum Piece {
    MoonDot,
    Satellite(u32),
    Text(String, u32),
    Separator,
    Gap(f32),
}

fn pieces(look: &Look) -> Vec<Piece> {
    let mut out = Vec::new();
    match look {
        Look::Hint(bright, dim) => {
            out.push(Piece::Gap(12.0));
            out.push(Piece::Text(bright.clone(), WHITE));
            out.push(Piece::Text(dim.clone(), GREY));
            out.push(Piece::Gap(12.0));
        }
        Look::Panel {
            style,
            fps,
            ping,
            loss,
        } => {
            let style = *style;
            out.push(Piece::Gap(if style == PanelStyle::Colors {
                12.0
            } else {
                9.0
            }));
            if style == PanelStyle::Moon {
                out.push(Piece::MoonDot);
                out.push(Piece::Gap(7.0));
            }
            let lines = [
                fps.map(|f| {
                    let text = f.map_or_else(|| "—".to_string(), |f| f.to_string());
                    (text, "FPS", fps_quality(f))
                }),
                ping.map(|p| {
                    let text = match p {
                        Some((ms, true)) => format!("≈{ms}"),
                        Some((ms, false)) => ms.to_string(),
                        None => "—".to_string(),
                    };
                    (text, crate::lang::tr("мс", "ms"), ping_quality(p))
                }),
            ];
            let mut first = true;
            for (value, unit, quality) in lines.into_iter().flatten() {
                if !first {
                    if style == PanelStyle::Satellites {
                        out.push(Piece::Gap(11.0));
                    } else {
                        out.push(Piece::Gap(9.0));
                        out.push(Piece::Separator);
                        out.push(Piece::Gap(9.0));
                    }
                }
                first = false;
                if style == PanelStyle::Satellites {
                    out.push(Piece::Satellite(quality_color(quality)));
                    out.push(Piece::Gap(6.0));
                }
                let number = if style == PanelStyle::Colors && quality != Quality::Unknown {
                    quality_color(quality)
                } else {
                    WHITE
                };
                out.push(Piece::Text(value, number));
                out.push(Piece::Gap(4.0));
                out.push(Piece::Text(unit.to_string(), GREY));
                if unit != "FPS"
                    && let Some(loss) = loss.filter(|&l| l > 0)
                {
                    out.push(Piece::Gap(8.0));
                    out.push(Piece::Text(
                        format!("{loss}%"),
                        quality_color(loss_quality(loss)),
                    ));
                    out.push(Piece::Gap(4.0));
                    out.push(Piece::Text(
                        crate::lang::tr("потерь", "loss").to_string(),
                        GREY,
                    ));
                }
            }
            out.push(Piece::Gap(12.0));
        }
    }
    out
}

impl Painter {
    fn format(&mut self, dpi: u32) -> windows::core::Result<IDWriteTextFormat> {
        if let Some((d, f)) = &self.format
            && *d == dpi
        {
            return Ok(f.clone());
        }
        let format = unsafe {
            self.dwrite.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                13.0 * dpi as f32 / 96.0,
                w!("ru-ru"),
            )?
        };
        self.format = Some((dpi, format.clone()));
        Ok(format)
    }

    fn layout(
        &self,
        format: &IDWriteTextFormat,
        text: &str,
    ) -> windows::core::Result<(IDWriteTextLayout, f32, f32)> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self
                .dwrite
                .CreateTextLayout(&wide, format, 4096.0, 1024.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            Ok((layout, m.widthIncludingTrailingWhitespace, m.height))
        }
    }

    fn draw(&mut self, hwnd: HWND, look: &Look, dpi: u32) -> windows::core::Result<(i32, i32)> {
        let s = dpi as f32 / 96.0;
        let format = self.format(dpi)?;
        let parts = pieces(look);
        let mut texts = Vec::new();
        let mut width = 0.0f32;
        for piece in &parts {
            width += match piece {
                Piece::MoonDot => 13.0 * s,
                Piece::Satellite(_) => 11.0 * s,
                Piece::Separator => s,
                Piece::Gap(g) => g * s,
                Piece::Text(text, _) => {
                    let (layout, w, h) = self.layout(&format, text)?;
                    texts.push((layout, w, h));
                    w
                }
            };
        }
        let (w, h) = (width.ceil() as i32, (28.0 * s).round() as i32);
        let (wf, hf) = (w as f32, h as f32);
        let mid = hf / 2.0;

        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    let _ = DeleteDC(dc);
                    return Err(error);
                }
            };
            let old = SelectObject(dc, bitmap.into());
            let rect = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let t = &self.target;
            let drawn = (|| -> windows::core::Result<()> {
                t.BindDC(dc, &rect)?;
                t.BeginDraw();
                t.Clear(Some(&color(0, 0.0)));
                let line = s;
                let shape = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: line / 2.0,
                        top: line / 2.0,
                        right: wf - line / 2.0,
                        bottom: hf - line / 2.0,
                    },
                    radiusX: (hf - line) / 2.0,
                    radiusY: (hf - line) / 2.0,
                };
                let bg = t.CreateSolidColorBrush(&color(BACKGROUND.0, BACKGROUND.1), None)?;
                t.FillRoundedRectangle(&shape, &bg);
                let border = t.CreateSolidColorBrush(&color(BORDER.0, BORDER.1), None)?;
                t.DrawRoundedRectangle(&shape, &border, line, None);

                let mut x = 0.0f32;
                let mut text = texts.iter();
                for piece in &parts {
                    match piece {
                        Piece::Gap(g) => x += g * s,
                        Piece::Separator => {
                            let brush = t.CreateSolidColorBrush(&color(0xFFFFFF, 0.16), None)?;
                            let top = Vector2 {
                                X: x + 0.5 * s,
                                Y: mid - 6.0 * s,
                            };
                            let bottom = Vector2 {
                                X: x + 0.5 * s,
                                Y: mid + 6.0 * s,
                            };
                            t.DrawLine(top, bottom, &brush, s, None);
                            x += s;
                        }
                        Piece::MoonDot => {
                            let cx = x + 6.5 * s;
                            let halo = t.CreateSolidColorBrush(&color(MID, 0.2), None)?;
                            t.FillEllipse(&ellipse(cx, mid, 6.5 * s), &halo);
                            let dot = t.CreateSolidColorBrush(&color(MID, 1.0), None)?;
                            t.FillEllipse(&ellipse(cx, mid, 3.5 * s), &dot);
                            x += 13.0 * s;
                        }
                        Piece::Satellite(rgb) => {
                            let cx = x + 5.5 * s;
                            let brush = t.CreateSolidColorBrush(&color(*rgb, 1.0), None)?;
                            t.DrawEllipse(&ellipse(cx, mid, 4.6 * s), &brush, 1.8 * s, None);
                            t.FillEllipse(&ellipse(cx, mid, 1.9 * s), &brush);
                            x += 11.0 * s;
                        }
                        Piece::Text(_, rgb) => {
                            if let Some((layout, tw, th)) = text.next() {
                                let brush = t.CreateSolidColorBrush(&color(*rgb, 1.0), None)?;
                                let origin = Vector2 {
                                    X: x,
                                    Y: (hf - th) / 2.0,
                                };
                                t.DrawTextLayout(
                                    origin,
                                    layout,
                                    &brush,
                                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                                );
                                x += tw;
                            }
                        }
                    }
                }
                t.EndDraw(None, None)
            })();
            if drawn.is_ok() {
                let size = SIZE { cx: w, cy: h };
                let from = POINT::default();
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = UpdateLayeredWindow(
                    hwnd,
                    None,
                    None,
                    Some(&size),
                    Some(dc),
                    Some(&from),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
            }
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            drawn?;
        }
        Ok((w, h))
    }
}

fn ellipse(x: f32, y: f32, r: f32) -> D2D1_ELLIPSE {
    D2D1_ELLIPSE {
        point: Vector2 { X: x, Y: y },
        radiusX: r,
        radiusY: r,
    }
}

pub fn draw(hwnd: HWND, look: &Look, dpi: u32) -> (i32, i32) {
    PAINTER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = new_painter().ok();
        }
        let Some(painter) = slot.as_mut() else {
            return (0, 0);
        };
        if let Some((_, _, _, size)) = painter
            .drawn
            .iter()
            .find(|(h, d, l, _)| *h == hwnd && *d == dpi && l == look)
        {
            return *size;
        }
        let Ok(size) = painter.draw(hwnd, look, dpi) else {
            return (0, 0);
        };
        painter.drawn.retain(|(h, _, _, _)| *h != hwnd);
        painter.drawn.push((hwnd, dpi, look.clone(), size));
        size
    })
}

pub fn forget(hwnd: HWND) {
    PAINTER.with(|cell| {
        if let Some(p) = cell.borrow_mut().as_mut() {
            p.drawn.retain(|(h, _, _, _)| *h != hwnd);
        }
    });
}

pub fn show_at(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

pub fn raise(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

pub fn set_click_through(hwnd: HWND, through: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_TRANSPARENT.0 as isize;
        let new = if through { ex | flag } else { ex & !flag };
        if new != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_thresholds() {
        assert_eq!(fps_quality(Some(144)), Quality::Good);
        assert_eq!(fps_quality(Some(60)), Quality::Good);
        assert_eq!(fps_quality(Some(45)), Quality::Mid);
        assert_eq!(fps_quality(Some(12)), Quality::Bad);
        assert_eq!(fps_quality(None), Quality::Unknown);
        assert_eq!(ping_quality(Some((46, true))), Quality::Good);
        assert_eq!(ping_quality(Some((90, false))), Quality::Mid);
        assert_eq!(ping_quality(Some((250, false))), Quality::Bad);
    }

    #[test]
    fn panel_with_both_lines_off_is_empty() {
        let off = Look::Panel {
            style: PanelStyle::Colors,
            fps: None,
            ping: None,
            loss: None,
        };
        assert!(off.is_empty());
        let fps = Look::Panel {
            style: PanelStyle::Moon,
            fps: Some(None),
            ping: None,
            loss: None,
        };
        assert!(!fps.is_empty());
    }
}

#[cfg(test)]
mod live {
    use super::*;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::DefWindowProcW;

    unsafe extern "system" fn proc_(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    #[test]
    #[ignore]
    fn panel_looks_live() {
        register(Some(proc_));
        let mut y = 120;
        let mut windows = Vec::new();
        for style in [PanelStyle::Colors, PanelStyle::Moon, PanelStyle::Satellites] {
            for (fps, ping) in [
                (Some(Some(144)), Some(Some((46, true)))),
                (Some(Some(42)), Some(Some((95, false)))),
                (Some(Some(12)), Some(None)),
            ] {
                let hwnd = create(Kind::Panel).unwrap();
                let look = Look::Panel {
                    style,
                    fps,
                    ping,
                    loss: Some(7),
                };
                let (w, _) = draw(hwnd, &look, 96);
                show_at(hwnd, 40 + windows.len() as i32 % 3 * (w + 20), y);
                windows.push(hwnd);
            }
            y += 44;
        }
        let hint = create(Kind::Hint).unwrap();
        draw(
            hint,
            &Look::Hint(
                "Перетащите панель мышью".into(),
                "   ·   Enter — готово".into(),
            ),
            96,
        );
        show_at(hint, 40, y);
        std::thread::sleep(std::time::Duration::from_secs(8));
    }
}
