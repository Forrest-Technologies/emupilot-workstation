//! Drawing with Direct2D. Coordinates are physical pixels; `Canvas::k` converts from 96-dpi units.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;

use emupilot_core::display::{Area, CursorShape, Frame};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};
use windows::core::*;
use windows_numerics::{Matrix3x2, Vector2};

use crate::icons::{Icon, Shape};
use crate::win::{client_rect, dpi_scale};

pub type Color = u32;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn contains(self, p: POINT) -> bool {
        let (x, y) = (p.x as f32, p.y as f32);
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn inset(self, d: f32) -> Self {
        Self { x: self.x + d, y: self.y + d, w: self.w - 2.0 * d, h: self.h - 2.0 * d }
    }

    pub fn native(self) -> RECT {
        RECT { left: self.x as i32, top: self.y as i32, right: self.right() as i32, bottom: self.bottom() as i32 }
    }

    fn d2d(self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() }
    }
}

fn rgb(c: Color) -> D2D1_COLOR_F {
    let part = |shift: u32| ((c >> shift) & 0xFF) as f32 / 255.0;
    // A zero top byte means opaque, so plain 0xRRGGBB constants work.
    D2D1_COLOR_F { r: part(16), g: part(8), b: part(0), a: if c >> 24 == 0 { 1.0 } else { part(24) } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Font {
    Normal,
    Bold,
    Heading,
    Title,
    Banner,
    Small,
    /// For numbers and code, with characters of the same width.
    Mono,
}

impl Font {
    fn spec(self) -> (PCWSTR, f32, DWRITE_FONT_WEIGHT) {
        const UI: PCWSTR = w!("Segoe UI");
        match self {
            Font::Normal => (UI, 12.0, DWRITE_FONT_WEIGHT_NORMAL),
            Font::Bold => (UI, 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            Font::Small => (UI, 11.0, DWRITE_FONT_WEIGHT_NORMAL),
            Font::Heading => (UI, 13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            Font::Title => (UI, 24.0, DWRITE_FONT_WEIGHT_NORMAL),
            Font::Banner => (UI, 36.0, DWRITE_FONT_WEIGHT_LIGHT),
            Font::Mono => (w!("Consolas"), 12.5, DWRITE_FONT_WEIGHT_NORMAL),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    /// Left, breaking into lines and starting at the top.
    Wrap,
}

pub struct Factory {
    pub d2d: ID2D1Factory,
    write: IDWriteFactory,
    formats: RefCell<HashMap<(Font, u32), IDWriteTextFormat>>,
    shapes: RefCell<HashMap<(usize, bool), ID2D1PathGeometry>>,
    round: ID2D1StrokeStyle,
}

thread_local! {
    static FACTORY: Factory = Factory::new().expect("Direct2D is not available");
}

pub fn with_factory<R>(f: impl FnOnce(&Factory) -> R) -> R {
    FACTORY.with(f)
}

impl Factory {
    fn new() -> Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let round = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?;
            Ok(Self {
                d2d,
                write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
                formats: RefCell::default(),
                shapes: RefCell::default(),
                round,
            })
        }
    }

    fn format(&self, font: Font, k: f32) -> IDWriteTextFormat {
        self.formats
            .borrow_mut()
            .entry((font, (k * 100.0) as u32))
            .or_insert_with(|| unsafe {
                let (family, size, weight) = font.spec();
                let format = self
                    .write
                    .CreateTextFormat(
                        family,
                        None,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size * k,
                        w!(""),
                    )
                    .expect("Windows makes do with another font when one is missing");
                if let Ok(sign) = self.write.CreateEllipsisTrimmingSign(&format) {
                    let trimming =
                        DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                    let _ = format.SetTrimming(&trimming, &sign);
                }
                format
            })
            .clone()
    }

    fn layout(&self, text: &str, font: Font, k: f32, w: f32, h: f32) -> Option<IDWriteTextLayout> {
        let units: Vec<u16> = text.encode_utf16().collect();
        unsafe { self.write.CreateTextLayout(&units, &self.format(font, k), w.max(0.0), h.max(0.0)) }.ok()
    }

    pub fn measure(&self, text: &str, font: Font, k: f32, width: f32) -> (f32, f32) {
        let mut m = DWRITE_TEXT_METRICS::default();
        if let Some(layout) = self.layout(text, font, k, width, 10_000.0) {
            let _ = unsafe { layout.GetMetrics(&mut m) };
        }
        (m.widthIncludingTrailingWhitespace.ceil(), m.height.ceil())
    }

    fn geometry(&self, shape: &Shape) -> Option<ID2D1PathGeometry> {
        let key = (shape.path.as_ptr() as usize, shape.stroke > 0.0);
        if let Some(g) = self.shapes.borrow().get(&key) {
            return Some(g.clone());
        }
        let g = build_path(&self.d2d, shape.path, shape.stroke == 0.0).ok()?;
        self.shapes.borrow_mut().insert(key, g.clone());
        Some(g)
    }

    fn draw_icon(&self, target: &ID2D1RenderTarget, brush: &ID2D1SolidColorBrush, icon: Icon, r: Rect, faded: bool) {
        let scale = r.w / 24.0;
        let matrix = Matrix3x2 { m11: scale, m12: 0.0, m21: 0.0, m22: scale, m31: r.x, m32: r.y };
        unsafe {
            target.SetTransform(&matrix);
            for shape in icon.shapes() {
                let Some(geometry) = self.geometry(shape) else { continue };
                let mut color = rgb(shape.color);
                if faded {
                    let gray = color.r * 0.3 + color.g * 0.59 + color.b * 0.11;
                    color = D2D1_COLOR_F { r: gray, g: gray, b: gray, a: color.a * 0.38 };
                }
                brush.SetColor(&color);
                if shape.stroke > 0.0 {
                    target.DrawGeometry(&geometry, brush, shape.stroke, &self.round);
                } else {
                    target.FillGeometry(&geometry, brush, None);
                }
            }
            target.SetTransform(&Matrix3x2::identity());
        }
    }

    /// A bitmap with transparency for menus, tree views and dialogs.
    pub fn icon_bitmap(&self, icon: Icon, size: i32, faded: bool) -> HBITMAP {
        unsafe {
            let (dc, bitmap, _) = dib(size, size);
            let old = SelectObject(dc, bitmap.into());
            let properties = D2D1_RENDER_TARGET_PROPERTIES { pixelFormat: PREMULTIPLIED, ..Default::default() };
            let area = RECT { left: 0, top: 0, right: size, bottom: size };
            let draw = || -> Result<()> {
                let target = self.d2d.CreateDCRenderTarget(&properties)?;
                target.BindDC(dc, &area)?;
                let brush = target.CreateSolidColorBrush(&rgb(0), None)?;
                target.BeginDraw();
                target.Clear(Some(&D2D1_COLOR_F::default()));
                self.draw_icon(&target, &brush, icon, Rect::new(0.0, 0.0, size as f32, size as f32), faded);
                target.EndDraw(None, None)
            };
            let _ = draw();
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
            bitmap
        }
    }
}

/// Makes an icon, or a cursor when a hot spot is given, from a premultiplied 32-bit bitmap.
pub fn icon_from_bitmap(color: HBITMAP, size: i32, hot_spot: Option<(u32, u32)>) -> HICON {
    unsafe {
        let mask = CreateBitmap(size, size, 1, 1, None);
        let info = ICONINFO {
            fIcon: hot_spot.is_none().into(),
            xHotspot: hot_spot.map_or(0, |h| h.0),
            yHotspot: hot_spot.map_or(0, |h| h.1),
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(mask.into());
        icon
    }
}

/// A top-down 32-bit bitmap in its own device context, and its pixels.
pub fn dib(width: i32, height: i32) -> (HDC, HBITMAP, *mut u32) {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
        (dc, bitmap, bits as *mut u32)
    }
}

const PREMULTIPLIED: D2D1_PIXEL_FORMAT =
    D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
const OPAQUE: D2D1_PIXEL_FORMAT =
    D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE };

/// Turns SVG path syntax into a geometry. Icons use the commands M L H V C A Z in both cases.
fn build_path(factory: &ID2D1Factory, path: &str, filled: bool) -> Result<ID2D1PathGeometry> {
    let mut tokens = Tokens { rest: path };
    unsafe {
        let geometry = factory.CreatePathGeometry()?;
        let sink = geometry.Open()?;
        let begin = if filled { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW };
        let (mut at, mut start, mut open) = (Vector2 { x: 0.0, y: 0.0 }, Vector2 { x: 0.0, y: 0.0 }, false);
        let mut command = 'M';
        while let Some(token) = tokens.command_or_number() {
            if let Some(c) = token {
                command = c;
            }
            let relative = command.is_ascii_lowercase();
            let base = if relative { at } else { Vector2 { x: 0.0, y: 0.0 } };
            let mut point = || {
                let (x, y) = (tokens.number(), tokens.number());
                Vector2 { x: base.x + x, y: base.y + y }
            };
            match command.to_ascii_uppercase() {
                'M' => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                    at = point();
                    start = at;
                    sink.BeginFigure(at, begin);
                    open = true;
                    // Further pairs after a move are lines.
                    command = if relative { 'l' } else { 'L' };
                }
                'L' => {
                    at = point();
                    sink.AddLine(at);
                }
                'H' => {
                    at.x = base.x + tokens.number();
                    sink.AddLine(at);
                }
                'V' => {
                    at.y = base.y + tokens.number();
                    sink.AddLine(at);
                }
                'C' => {
                    let (point1, point2, point3) = (point(), point(), point());
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1, point2, point3 });
                    at = point3;
                }
                'A' => {
                    let size = D2D_SIZE_F { width: tokens.number(), height: tokens.number() };
                    let rotation = tokens.number();
                    let (large, sweep) = (tokens.number() != 0.0, tokens.number() != 0.0);
                    at = Vector2 { x: base.x + tokens.number(), y: base.y + tokens.number() };
                    sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: at,
                        size,
                        rotationAngle: rotation,
                        sweepDirection: if sweep {
                            D2D1_SWEEP_DIRECTION_CLOCKWISE
                        } else {
                            D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                        },
                        arcSize: if large { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
                    });
                }
                'Z' => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    }
                    open = false;
                    at = start;
                }
                _ => break,
            }
        }
        if open {
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close()?;
        Ok(geometry)
    }
}

struct Tokens<'a> {
    rest: &'a str,
}

impl Tokens<'_> {
    fn skip(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', ',', '\n']);
    }

    /// `None` at the end, `Some(None)` when a number follows and the previous command repeats.
    fn command_or_number(&mut self) -> Option<Option<char>> {
        self.skip();
        let c = self.rest.chars().next()?;
        if c.is_ascii_alphabetic() {
            self.rest = &self.rest[1..];
            return Some(Some(c));
        }
        Some(None)
    }

    fn number(&mut self) -> f32 {
        self.skip();
        let mut seen_dot = false;
        let end = self
            .rest
            .char_indices()
            .find(|&(i, c)| {
                let stop = !(c.is_ascii_digit() || (c == '.' && !seen_dot) || (c == '-' && i == 0));
                seen_dot |= c == '.';
                stop
            })
            .map_or(self.rest.len(), |(i, _)| i);
        let (number, rest) = self.rest.split_at(end);
        self.rest = rest;
        number.parse().unwrap_or(0.0)
    }
}

/// A window surface. Create one per window and call [`Canvas::draw`] from `WM_PAINT`.
pub struct Canvas {
    target: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    pub k: f32,
    pub width: f32,
    pub height: f32,
    /// Bitmaps belong to one surface; a different serial means they have to be created again.
    pub serial: u32,
}

thread_local! {
    static SERIAL: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Has the next surface that is painted end up in memory instead.
#[cfg(test)]
pub enum Sketch {
    Wanted,
    Done(emupilot_winkit::image::Image),
}

#[cfg(test)]
thread_local! {
    pub static SKETCH: std::cell::Cell<Option<Sketch>> = const { std::cell::Cell::new(None) };
}

impl Canvas {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let area = client_rect(hwnd);
        let size = D2D_SIZE_U { width: area.right.max(1) as u32, height: area.bottom.max(1) as u32 };
        with_factory(|f| unsafe {
            let target = f.d2d.CreateHwndRenderTarget(
                &D2D1_RENDER_TARGET_PROPERTIES { pixelFormat: OPAQUE, dpiX: 96.0, dpiY: 96.0, ..Default::default() },
                &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: size,
                    // Waiting for vertical sync here would hold up the whole interface.
                    presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                },
            )?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
            let brush = target.CreateSolidColorBrush(&rgb(0), None)?;
            SERIAL.set(SERIAL.get() + 1);
            let (width, height) = (size.width as f32, size.height as f32);
            Ok(Self { target: target.into(), brush, k: dpi_scale(hwnd), width, height, serial: SERIAL.get() })
        })
    }

    /// Paints into memory, which works without a display.
    #[cfg(test)]
    fn sketch(hwnd: HWND, paint: impl Fn(&Canvas)) -> Result<emupilot_winkit::image::Image> {
        let area = client_rect(hwnd);
        let (width, height) = (area.right.max(1), area.bottom.max(1));
        let (dc, bitmap, pixels) = dib(width, height);
        let old = unsafe { SelectObject(dc, bitmap.into()) };
        let canvas = with_factory(|f| unsafe {
            let properties = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: OPAQUE,
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let target = f.d2d.CreateDCRenderTarget(&properties)?;
            target.BindDC(dc, &area)?;
            let brush = target.CreateSolidColorBrush(&rgb(0), None)?;
            SERIAL.set(SERIAL.get() + 1);
            let (width, height) = (width as f32, height as f32);
            Ok::<_, Error>(Self {
                target: target.into(),
                brush,
                k: dpi_scale(hwnd),
                width,
                height,
                serial: SERIAL.get(),
            })
        })?;
        unsafe {
            canvas.target.BeginDraw();
            paint(&canvas);
            canvas.target.EndDraw(None, None)?;
            let _ = GdiFlush();
            let drawn = std::slice::from_raw_parts(pixels, (width * height) as usize);
            let pixels = drawn.iter().map(|p| p | 0xFF00_0000).collect();
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
            let _ = DeleteObject(bitmap.into());
            Ok(emupilot_winkit::image::Image { width: width as u32, height: height as u32, pixels })
        }
    }

    /// Runs `paint` between `BeginDraw` and `EndDraw`, recreating the surface when the device was lost.
    pub fn paint(slot: &RefCell<Option<Canvas>>, hwnd: HWND, paint: impl Fn(&Canvas)) {
        #[cfg(test)]
        if let Some(Sketch::Wanted) = SKETCH.take() {
            let drawn = Self::sketch(hwnd, paint);
            return SKETCH.set(drawn.ok().map(Sketch::Done));
        }
        for _ in 0..2 {
            if slot.borrow().is_none() {
                *slot.borrow_mut() = Canvas::new(hwnd).ok();
            }
            let mut canvas = slot.borrow_mut();
            let Some(c) = canvas.as_mut() else { return };
            let area = client_rect(hwnd);
            let size = D2D_SIZE_U { width: area.right.max(1) as u32, height: area.bottom.max(1) as u32 };
            if (size.width as f32, size.height as f32) != (c.width, c.height) {
                let _ = c.target.cast::<ID2D1HwndRenderTarget>().and_then(|window| unsafe { window.Resize(&size) });
                (c.width, c.height) = (size.width as f32, size.height as f32);
            }
            c.k = dpi_scale(hwnd);
            unsafe { c.target.BeginDraw() };
            paint(c);
            if unsafe { c.target.EndDraw(None, None) }.is_ok() {
                return;
            }
            *canvas = None;
        }
    }

    /// Rounded so that edges stay on pixel boundaries.
    pub fn u(&self, units: f32) -> f32 {
        (units * self.k).round()
    }

    fn color(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&rgb(c)) };
        &self.brush
    }

    pub fn clear(&self, c: Color) {
        unsafe { self.target.Clear(Some(&rgb(c))) };
    }

    pub fn fill(&self, r: Rect, c: Color) {
        unsafe { self.target.FillRectangle(&r.d2d(), self.color(c)) };
    }

    pub fn frame(&self, r: Rect, c: Color) {
        let w = self.k.floor().max(1.0);
        self.fill(Rect::new(r.x, r.y, r.w, w), c);
        self.fill(Rect::new(r.x, r.bottom() - w, r.w, w), c);
        self.fill(Rect::new(r.x, r.y, w, r.h), c);
        self.fill(Rect::new(r.right() - w, r.y, w, r.h), c);
    }

    pub fn round(&self, r: Rect, radius: f32, c: Color) {
        let radius = radius * self.k;
        let shape = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.target.FillRoundedRectangle(&shape, self.color(c)) };
    }

    pub fn measure(&self, text: &str, font: Font) -> f32 {
        with_factory(|f| f.measure(text, font, self.k, 10_000.0).0)
    }

    pub fn text(&self, text: &str, r: Rect, font: Font, c: Color, align: Align) {
        with_factory(|f| unsafe {
            let Some(layout) = f.layout(text, font, self.k, r.w, r.h) else { return };
            let _ = layout.SetWordWrapping(if align == Align::Wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            if align != Align::Wrap {
                let _ = layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            }
            if align == Align::Center {
                let _ = layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            }
            let origin = Vector2 { x: r.x, y: r.y };
            self.target.DrawTextLayout(origin, &layout, self.color(c), D2D1_DRAW_TEXT_OPTIONS_CLIP);
        });
    }

    pub fn icon(&self, icon: Icon, x: f32, y: f32, size: f32, faded: bool) {
        with_factory(|f| f.draw_icon(&self.target, &self.brush, icon, Rect::new(x, y, size, size), faded));
    }

    /// Draws a pointer with its upper left corner at `x`, `y`.
    pub fn pointer(&self, shape: &CursorShape, x: f32, y: f32, scale: f32) {
        if shape.pixels.len() < shape.width * shape.height {
            return;
        }
        let properties = D2D1_BITMAP_PROPERTIES { pixelFormat: PREMULTIPLIED, dpiX: 96.0, dpiY: 96.0 };
        let size = D2D_SIZE_U { width: shape.width as u32, height: shape.height as u32 };
        let pixels = Some(shape.pixels.as_ptr() as *const c_void);
        // SAFETY: the check above makes sure that all the rows are there.
        if let Ok(bitmap) = unsafe { self.target.CreateBitmap(size, pixels, size.width * 4, &properties) } {
            let to = Rect::new(x, y, size.width as f32 * scale, size.height as f32 * scale);
            self.draw_bitmap(&bitmap, to, None, scale != 1.0);
        }
    }

    /// An opaque bitmap to be filled with [`update_bitmap`].
    pub fn bitmap(&self, width: u32, height: u32) -> Option<ID2D1Bitmap> {
        let properties = D2D1_BITMAP_PROPERTIES { pixelFormat: OPAQUE, dpiX: 96.0, dpiY: 96.0 };
        unsafe { self.target.CreateBitmap(D2D_SIZE_U { width, height }, None, 0, &properties) }.ok()
    }

    pub fn draw_bitmap(&self, bitmap: &ID2D1Bitmap, to: Rect, from: Option<Rect>, smooth: bool) {
        let mode = if smooth {
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR
        } else {
            D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        };
        let from = from.map(Rect::d2d);
        unsafe { self.target.DrawBitmap(bitmap, Some(&to.d2d()), 1.0, mode, from.as_ref().map(|r| r as *const _)) };
    }

    pub fn clip(&self, r: Rect, draw: impl FnOnce()) {
        unsafe {
            self.target.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_ALIASED);
            draw();
            self.target.PopAxisAlignedClip();
        }
    }
}

/// Copies a part of the guest's screen to the same place in `bitmap`.
pub fn update_bitmap(bitmap: &ID2D1Bitmap, frame: &Frame, part: &Area) {
    if part.w == 0 || part.h == 0 || !frame.contains(part) {
        return;
    }
    let edge = |v: usize| v as u32;
    let target = D2D_RECT_U {
        left: edge(part.x),
        top: edge(part.y),
        right: edge(part.x + part.w),
        bottom: edge(part.y + part.h),
    };
    // SAFETY: the frame has every row of the part; the bitmap checks its own bounds.
    let _ = unsafe { bitmap.CopyFromMemory(Some(&target), frame.at(part.x, part.y).cast(), edge(frame.stride * 4)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_is_a_valid_drawing() {
        with_factory(|f| {
            for icon in Icon::ALL {
                for shape in icon.shapes() {
                    assert!(f.geometry(shape).is_some(), "{icon:?}: {}", shape.path);
                }
                let bitmap = f.icon_bitmap(*icon, 24, false);
                let mut info = DIBSECTION::default();
                unsafe {
                    GetObjectW(bitmap.into(), size_of::<DIBSECTION>() as i32, Some(&mut info as *mut _ as *mut c_void))
                };
                let pixels = unsafe { std::slice::from_raw_parts(info.dsBm.bmBits as *const u32, 24 * 24) };
                assert!(pixels.iter().any(|p| p >> 24 > 100), "{icon:?} draws nothing");
                let _ = unsafe { DeleteObject(bitmap.into()) };
            }
        });
    }

    #[test]
    fn numbers_split_like_svg() {
        let mut t = Tokens { rest: "1.5-2,.25.5 3" };
        let all: Vec<f32> = (0..5).map(|_| t.number()).collect();
        assert_eq!(all, [1.5, -2.0, 0.25, 0.5, 3.0]);
    }
}

#[cfg(test)]
mod assets {
    use super::*;

    /// Rebuilds `res/app.ico` from [`Icon::App`]: `cargo test write_app_icon -- --ignored`.
    #[test]
    #[ignore = "writes to the source tree"]
    fn write_app_icon() {
        let sizes = [16, 20, 24, 32, 40, 48, 64, 256];
        let (mut directory, mut images) = (vec![0u8, 0, 1, 0, sizes.len() as u8, 0], Vec::new());
        for size in sizes {
            let bitmap = with_factory(|f| f.icon_bitmap(Icon::App, size, false));
            let mut info = DIBSECTION::default();
            unsafe {
                GetObjectW(bitmap.into(), size_of::<DIBSECTION>() as i32, Some(&mut info as *mut _ as *mut c_void))
            };
            let n = size as usize;
            let pixels = unsafe { std::slice::from_raw_parts(info.dsBm.bmBits as *const u32, n * n) };
            let mut image = Vec::new();
            // Icons store twice the height: colors, then a one-bit mask.
            for value in [40, size as u32, 2 * size as u32, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
                image.extend(value.to_le_bytes());
            }
            for row in pixels.chunks(n).rev() {
                for p in row {
                    let a = p >> 24;
                    let c = |shift: u32| (((p >> shift) & 0xFF) * 255).checked_div(a).unwrap_or(0).min(255) as u8;
                    image.extend([c(0), c(8), c(16), a as u8]);
                }
            }
            image.extend(vec![0; n * n.div_ceil(32) * 4]);
            let offset = 6 + sizes.len() * 16 + images.len();
            directory.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
            directory.extend((image.len() as u32).to_le_bytes());
            directory.extend((offset as u32).to_le_bytes());
            images.extend(image);
        }
        directory.extend(images);
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/res/app.ico"), directory).unwrap();
    }
}
