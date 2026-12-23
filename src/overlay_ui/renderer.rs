//! Direct2D drawing of one animation `Frame` into a composition swapchain.

use super::{CENTER_X, CENTER_Y, WIN_H, WIN_W};
use crate::animations::{Frame, Phase, TextWidths, BAR_PITCH, BAR_W, CONTENT_X, ICON_X};
use std::mem::ManuallyDrop;
use windows::core::{w, Interface, Result, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows_numerics::{Matrix3x2, Vector2};

static INTER: &[u8] = include_bytes!("../../assets/Inter-Medium.ttf");
const FONT_SIZE: f32 = 15.5;

const TEXT_LIGHT: u32 = 0x2F3545;
const TEXT_DARK: u32 = 0xF5F5F7;
const ORANGE: u32 = 0xFF5A2E;
const GREY_LIGHT: u32 = 0xD3D5DB;
const GREY_DARK: u32 = 0x585C68;
const RED: u32 = 0xFF3B47;
const GREEN: u32 = 0x35CF7C;

fn color(rgb: u32, a: f32) -> D2D1_COLOR_F {
    let c = |shift: u32| ((rgb >> shift) & 255) as f32 / 255.0;
    D2D1_COLOR_F { r: c(16), g: c(8), b: c(0), a }
}

fn mix(a: u32, b: u32, t: f32) -> D2D1_COLOR_F {
    let (a, b) = (color(a, 1.0), color(b, 1.0));
    let m = |x: f32, y: f32| x + (y - x) * t;
    D2D1_COLOR_F { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b), a: 1.0 }
}

fn v(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn ellipse(x: f32, y: f32, r: f32) -> D2D1_ELLIPSE {
    D2D1_ELLIPSE { point: v(x, y), radiusX: r, radiusY: r }
}

fn pill(cx: f32, cy: f32, w: f32, h: f32) -> D2D1_ROUNDED_RECT {
    let r = w.min(h) / 2.0;
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F { left: cx - w / 2.0, top: cy - h / 2.0, right: cx + w / 2.0, bottom: cy + h / 2.0 },
        radiusX: r,
        radiusY: r,
    }
}

/// Anisotropic scale around (`cx`, `cy`), then a vertical shift.
fn scale_xy(sx: f32, sy: f32, cx: f32, cy: f32, dy: f32) -> Matrix3x2 {
    Matrix3x2 { M11: sx, M12: 0.0, M21: 0.0, M22: sy, M31: cx * (1.0 - sx), M32: cy * (1.0 - sy) + dy }
}

/// Uniform scale around (`cx`, `cy`), then a vertical shift.
fn scale_at(s: f32, cx: f32, cy: f32, dy: f32) -> Matrix3x2 {
    scale_xy(s, s, cx, cy, dy)
}

fn after(a: Matrix3x2, b: Matrix3x2) -> Matrix3x2 {
    // Both are scale + translation only.
    Matrix3x2 { M11: a.M11 * b.M11, M12: 0.0, M21: 0.0, M22: a.M22 * b.M22, M31: a.M31 * b.M11 + b.M31, M32: a.M32 * b.M22 + b.M32 }
}

struct Label {
    layout: IDWriteTextLayout,
    width: f32,
    height: f32,
}

struct Texts {
    factory: IDWriteFactory5,
    loader: IDWriteInMemoryFontFileLoader,
    format: IDWriteTextFormat,
}

impl Texts {
    unsafe fn new() -> Result<Self> {
        let factory: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED)?;
        let loader = factory.CreateInMemoryFontFileLoader()?;
        factory.RegisterFontFileLoader(&loader)?;
        let file = loader.CreateInMemoryFontFileReference(&factory, INTER.as_ptr().cast(), INTER.len() as u32, None)?;
        let builder = factory.CreateFontSetBuilder()?;
        builder.AddFontFile(&file)?;
        let fonts: IDWriteFontCollection = factory.CreateFontCollectionFromFontSet(&builder.CreateFontSet()?)?.cast()?;
        let mut name = [0u16; 64];
        fonts.GetFontFamily(0)?.GetFamilyNames()?.GetString(0, &mut name)?;
        let format = factory.cast::<IDWriteFactory>()?.CreateTextFormat(
            windows::core::PCWSTR(name.as_ptr()),
            &fonts,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            FONT_SIZE,
            w!("en-US"),
        )?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(Self { factory, loader, format })
    }

    unsafe fn label(&self, text: &str) -> Result<Label> {
        let layout = self.factory.CreateTextLayout(&HSTRING::from(text), &self.format, WIN_W, 40.0)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut m)?;
        Ok(Label { layout, width: m.width, height: m.height })
    }
}

impl Drop for Texts {
    fn drop(&mut self) {
        unsafe {
            let _ = self.factory.UnregisterFontFileLoader(&self.loader);
        }
    }
}

pub struct Renderer {
    pub dpi: f32,
    pub dark: bool,
    pub swapchain: IDXGISwapChain2,
    waitable: HANDLE,
    factory: ID2D1Factory1,
    dc: ID2D1DeviceContext,
    screen: ID2D1Bitmap1,
    canvas: ID2D1Bitmap1,
    shadows: [(ID2D1Effect, f32); 2],
    blur: ID2D1Effect,
    solid: ID2D1SolidColorBrush,
    glass: ID2D1LinearGradientBrush,
    shimmer: ID2D1LinearGradientBrush,
    bars: ID2D1LinearGradientBrush,
    dot: ID2D1LinearGradientBrush,
    ink: ID2D1LinearGradientBrush,
    glow: ID2D1RadialGradientBrush,
    round: ID2D1StrokeStyle1,
    texts: Texts,
    labels: [Label; 3],
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.waitable);
        }
    }
}

unsafe fn device() -> Result<ID3D11Device> {
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT
        | D3D11_CREATE_DEVICE_SINGLETHREADED
        | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
    let make = |kind| {
        let mut d = None;
        D3D11CreateDevice(None, kind, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut d), None, None)
            .map(|_| d.unwrap())
    };
    make(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| make(D3D_DRIVER_TYPE_WARP))
}

unsafe fn shadow(dc: &ID2D1DeviceContext, sigma: f32, alpha: f32) -> Result<ID2D1Effect> {
    let e = dc.CreateEffect(&CLSID_D2D1Shadow)?;
    set_float(&e, D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32, sigma)?;
    let c: Vec<u8> = [0.10f32, 0.12, 0.18, alpha].iter().flat_map(|f| f.to_ne_bytes()).collect();
    e.SetValue(D2D1_SHADOW_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &c)?;
    Ok(e)
}

unsafe fn set_float(e: &ID2D1Effect, prop: u32, x: f32) -> Result<()> {
    e.SetValue(prop, D2D1_PROPERTY_TYPE_FLOAT, &x.to_ne_bytes())
}

impl Renderer {
    pub fn new(dpi: f32, glass_alpha: f32, dark: bool) -> Result<Self> {
        unsafe {
            let d3d = device()?;
            let dxgi: IDXGIDevice = d3d.cast()?;
            let px = |dip: f32| (dip * dpi / 96.0).round() as u32;
            let (w, h) = (px(WIN_W), px(WIN_H));
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
                ..Default::default()
            };
            let swapchain: IDXGISwapChain2 = dxgi
                .GetAdapter()?
                .GetParent::<IDXGIFactory2>()?
                .CreateSwapChainForComposition(&d3d, &desc, None)?
                .cast()?;
            swapchain.SetMaximumFrameLatency(1)?;
            let waitable = swapchain.GetFrameLatencyWaitableObject();

            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dc = factory.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetDpi(dpi, dpi);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

            let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
            let props = |options| D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: format,
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: options,
                colorContext: ManuallyDrop::new(None),
            };
            let back: IDXGISurface = swapchain.GetBuffer(0)?;
            let screen =
                dc.CreateBitmapFromDxgiSurface(&back, Some(&props(D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW)))?;
            let canvas = dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props(D2D1_BITMAP_OPTIONS_TARGET))?;

            let stops = |list: &[(f32, D2D1_COLOR_F)]| {
                let s: Vec<_> = list.iter().map(|&(position, color)| D2D1_GRADIENT_STOP { position, color }).collect();
                dc.cast::<ID2D1RenderTarget>()?.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            };
            let linear = |list: &[(f32, D2D1_COLOR_F)]| dc.CreateLinearGradientBrush(&Default::default(), None, &stops(list)?);

            let round = factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES1 {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 1.0,
                    ..Default::default()
                },
                None,
            )?;
            let texts = Texts::new()?;
            let labels = [texts.label("Transcribing")?, texts.label("Inserted")?, texts.label("")?];
            let (g0, g1) = if dark { (0x24252C, 0x18191E) } else { (0xFFFFFF, 0xF3F4F7) };
            let text_rgb = if dark { TEXT_DARK } else { TEXT_LIGHT };
            let (sh0, sh1) = if dark { (0.44, 0.22) } else { (0.20, 0.10) };
            let shimmer_a = if dark { 0.22 } else { 0.55 };
            Ok(Self {
                dpi,
                dark,
                waitable,
                screen,
                canvas,
                shadows: [(shadow(&dc, 16.0, sh0)?, 9.0), (shadow(&dc, 2.5, sh1)?, 1.5)],
                blur: dc.CreateEffect(&CLSID_D2D1GaussianBlur)?,
                solid: dc.CreateSolidColorBrush(&color(0, 1.0), None)?,
                glass: linear(&[(0.0, color(g0, glass_alpha)), (1.0, color(g1, glass_alpha))])?,
                shimmer: linear(&[
                    (0.0, color(0xFFFFFF, 0.0)),
                    (0.5, color(0xFFFFFF, shimmer_a)),
                    (1.0, color(0xFFFFFF, 0.0)),
                ])?,
                bars: linear(&[(0.0, color(0xF0502E, 1.0)), (1.0, color(0xFF944D, 1.0))])?,
                dot: linear(&[(0.0, color(0xFF4A62, 1.0)), (1.0, color(0xFF2B38, 1.0))])?,
                ink: linear(&[(0.0, color(text_rgb, 1.0)), (1.0, color(text_rgb, 0.0))])?,
                glow: dc.CreateRadialGradientBrush(
                    &Default::default(),
                    None,
                    &stops(&[(0.0, color(RED, 1.0)), (0.55, color(RED, 0.75)), (1.0, color(RED, 0.0))])?,
                )?,
                round,
                texts,
                labels,
                swapchain,
                factory,
                dc,
            })
        }
    }

    pub fn set_error(&mut self, text: &str) {
        if let Ok(l) = unsafe { self.texts.label(text) } {
            self.labels[2] = l;
        }
    }

    pub fn widths(&self) -> TextWidths {
        let [t, i, e] = &self.labels;
        TextWidths { transcribing: t.width, inserted: i.width, error: e.width }
    }

    /// Blocks until the compositor wants the next frame, i.e. at display refresh rate.
    pub fn wait(&self) {
        unsafe {
            WaitForSingleObject(self.waitable, 100);
        }
    }

    pub fn present(&self) -> Result<()> {
        unsafe { self.swapchain.Present(1, DXGI_PRESENT(0)).ok() }
    }

    pub fn draw(&self, f: &Frame) -> Result<()> {
        unsafe {
            let dc = &self.dc;
            let shape = pill(CENTER_X, CENTER_Y, f.width, f.height);
            let outer = scale_xy(f.scale * f.scale_x, f.scale * f.scale_y, CENTER_X, CENTER_Y, f.offset_y);
            let identity = scale_at(1.0, 0.0, 0.0, 0.0);

            dc.BeginDraw();
            let mask = dc.CreateCommandList()?;
            dc.SetTarget(&mask);
            dc.SetTransform(&identity);
            self.paint(0, 1.0);
            dc.FillRoundedRectangle(&shape, &self.solid);

            dc.SetTarget(&self.canvas);
            mask.Close()?;
            dc.Clear(Some(&color(0, 0.0)));
            dc.SetTransform(&outer);
            for (effect, dy) in &self.shadows {
                effect.SetInput(0, &mask, true);
                let out = effect.GetOutput()?;
                dc.DrawImage(&out, Some(&v(0.0, *dy)), None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            }

            // Expanding accent energy halo (Sonic Bloom / Orbital Pulse).
            if f.halo > 0.005 && f.halo < 0.995 {
                let expand = f.halo * 22.0;
                let a = (1.0 - f.halo).powf(1.8) * if self.dark { 0.55 } else { 0.42 };
                let halo_rgb = if f.layers[Phase::Inserted as usize] > 0.3 { GREEN } else { ORANGE };
                self.paint(halo_rgb, a);
                dc.DrawRoundedRectangle(
                    &pill(CENTER_X, CENTER_Y, f.width + expand, f.height + expand),
                    &self.solid,
                    2.4 * (1.0 - f.halo * 0.5),
                    None,
                );
            }

            // Copy instead of blend: the shadow must not grey out the glass from below.
            self.glass.SetStartPoint(v(0.0, shape.rect.top));
            self.glass.SetEndPoint(v(0.0, shape.rect.bottom));
            dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            dc.FillRoundedRectangle(&shape, &self.glass);
            dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);

            // Diagonal specular glass shimmer sweep (Orbital Pulse / Magnetic Snap).
            if f.shimmer > -0.4 && f.shimmer < 1.35 {
                let geom = self.factory.CreateRoundedRectangleGeometry(&shape)?;
                let layer = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: shape.rect,
                    geometricMask: ManuallyDrop::new(Some(geom.cast()?)),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: identity,
                    opacity: 1.0,
                    ..Default::default()
                };
                dc.PushLayer(&layer, None);
                let cx = shape.rect.left - 30.0 + f.shimmer * (f.width + 60.0);
                self.shimmer.SetStartPoint(v(cx - 34.0, shape.rect.top));
                self.shimmer.SetEndPoint(v(cx + 34.0, shape.rect.bottom));
                dc.FillRoundedRectangle(&shape, &self.shimmer);
                dc.PopLayer();
            }

            if self.dark {
                self.paint(0x000000, 0.55);
                dc.DrawRoundedRectangle(&pill(CENTER_X, CENTER_Y, f.width + 0.8, f.height + 0.8), &self.solid, 0.9, None);
                self.paint(0xFFFFFF, 0.16);
                dc.DrawRoundedRectangle(&pill(CENTER_X, CENTER_Y, f.width - 1.0, f.height - 1.0), &self.solid, 1.0, None);
            } else {
                self.paint(0x1C2233, 0.07);
                dc.DrawRoundedRectangle(&pill(CENTER_X, CENTER_Y, f.width + 0.6, f.height + 0.6), &self.solid, 0.7, None);
                self.paint(0xFFFFFF, 0.95);
                dc.DrawRoundedRectangle(&pill(CENTER_X, CENTER_Y, f.width - 1.0, f.height - 1.0), &self.solid, 1.0, None);
            }

            dc.SetTransform(&after(scale_at(f.content_scale, CENTER_X, CENTER_Y, 0.0), outer));
            self.content(f, shape.rect.left)?;
            dc.SetTransform(&identity);

            dc.SetTarget(&self.screen);
            dc.Clear(Some(&color(0, 0.0)));
            let opacity = f.opacity.clamp(0.0, 1.0);
            if f.blur > 0.3 {
                // The blur reads the canvas; without this it may run before the canvas is filled.
                dc.Flush(None, None)?;
                self.blur.SetInput(0, &self.canvas, true);
                set_float(&self.blur, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, f.blur * 0.6)?;
                let layer = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: D2D_RECT_F { left: 0.0, top: 0.0, right: WIN_W, bottom: WIN_H },
                    maskTransform: identity,
                    opacity,
                    ..Default::default()
                };
                dc.PushLayer(&layer, None);
                let out = self.blur.GetOutput()?;
                dc.DrawImage(&out, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                dc.PopLayer();
            } else {
                dc.DrawBitmap(&self.canvas, None, opacity, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
            }
            dc.EndDraw(None, None)
        }
    }

    unsafe fn paint(&self, rgb: u32, a: f32) {
        self.solid.SetColor(&color(rgb, a));
    }

    unsafe fn content(&self, f: &Frame, left: f32) -> Result<()> {
        let (dc, x, y) = (&self.dc, left + ICON_X, CENTER_Y);
        let alpha = |p: Phase| f.layers[p as usize].clamp(0.0, 1.0);
        const MIN: f32 = 0.004;

        let a = alpha(Phase::Recording);
        if a > MIN {
            let r = 12.0 + 2.6 * f.pulse;
            self.glow.SetCenter(v(x, y));
            self.glow.SetRadiusX(r);
            self.glow.SetRadiusY(r);
            self.glow.SetOpacity(a * (0.26 + 0.20 * f.pulse));
            dc.FillEllipse(&ellipse(x, y, r), &self.glow);
            self.dot.SetStartPoint(v(x, y - 7.0));
            self.dot.SetEndPoint(v(x, y + 7.0));
            self.dot.SetOpacity(a);
            dc.FillEllipse(&ellipse(x, y, 6.7 + 0.4 * f.pulse), &self.dot);

            let start = left + CONTENT_X;
            self.bars.SetStartPoint(v(start, 0.0));
            self.bars.SetEndPoint(v(start + f.bars.len() as f32 * BAR_PITCH, 0.0));
            for (i, (&h, &alpha)) in f.bars.iter().zip(&f.bar_alpha).enumerate() {
                if alpha * a > MIN {
                    self.bars.SetOpacity(alpha * a);
                    let cx = start + i as f32 * BAR_PITCH + BAR_W / 2.0;
                    dc.FillRoundedRectangle(&pill(cx, y, BAR_W, h), &self.bars);
                }
            }
        }

        let a = alpha(Phase::Transcribing);
        if a > MIN {
            let dot_grey = if self.dark { GREY_DARK } else { GREY_LIGHT };
            for (i, &t) in f.dots.iter().enumerate() {
                let t = t.clamp(0.0, 1.0);
                self.solid.SetColor(&D2D1_COLOR_F { a, ..mix(dot_grey, ORANGE, t) });
                dc.FillEllipse(&ellipse(x + (i as f32 - 1.0) * 7.8, y, 2.45 + 0.45 * t), &self.solid);
            }
            self.label(0, a, f, left);
        }

        let s = f.check_scale.max(0.0);
        let a = alpha(Phase::Inserted);
        if a > MIN {
            self.paint(GREEN, a);
            dc.FillEllipse(&ellipse(x, y, 10.0 * s), &self.solid);
            self.check(x, y, s, f.check_draw, a)?;
            self.label(1, a, f, left);
        }

        let a = alpha(Phase::Error);
        if a > MIN {
            self.paint(RED, 0.13 * a);
            dc.FillEllipse(&ellipse(x, y, 10.0 * s), &self.solid);
            self.paint(0xF0323E, a);
            dc.DrawLine(v(x, y - 4.6 * s), v(x, y + 0.9 * s), &self.solid, 2.1 * s, &self.round);
            dc.FillEllipse(&ellipse(x, y + 4.6 * s, 1.3 * s), &self.solid);
            self.label(2, a, f, left);
        }
        Ok(())
    }

    unsafe fn label(&self, i: usize, a: f32, f: &Frame, left: f32) {
        let l = &self.labels[i];
        // Text dissolves toward the moving right edge while the capsule morphs.
        let edge = left + f.width - 6.0;
        self.ink.SetStartPoint(v(edge - 14.0, 0.0));
        self.ink.SetEndPoint(v(edge, 0.0));
        self.ink.SetOpacity(a);
        self.dc.DrawTextLayout(v(left + CONTENT_X, CENTER_Y - l.height / 2.0), &l.layout, &self.ink, D2D1_DRAW_TEXT_OPTIONS_NO_SNAP);
    }

    /// The first `t` (0..1) of the check mark's path.
    unsafe fn check(&self, x: f32, y: f32, s: f32, t: f32, a: f32) -> Result<()> {
        const P: [(f32, f32); 3] = [(-4.3, 0.5), (-1.3, 3.6), (4.5, -3.6)];
        if t <= 0.01 {
            return Ok(());
        }
        let len = |i: usize| (P[i + 1].0 - P[i].0).hypot(P[i + 1].1 - P[i].1);
        let mut left = t.min(1.0) * (len(0) + len(1));
        let at = |p: (f32, f32)| v(x + p.0 * s, y + p.1 * s);
        let path = self.factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        sink.BeginFigure(at(P[0]), D2D1_FIGURE_BEGIN_HOLLOW);
        for i in 0..2 {
            let k = (left / len(i)).clamp(0.0, 1.0);
            if k > 0.0 {
                sink.AddLine(at((P[i].0 + (P[i + 1].0 - P[i].0) * k, P[i].1 + (P[i + 1].1 - P[i].1) * k)));
            }
            left -= len(i);
        }
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        self.paint(0xFFFFFF, a);
        self.dc.DrawGeometry(&path, &self.solid, 2.1 * s, &self.round);
        Ok(())
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::animations::{Preset, Scene};

    fn check(r: &Renderer, f: &Frame) {
        if let Err(e) = r.draw(f) {
            panic!("size {}x{} blur {} opacity {} scale {} content {}: {e}", f.width, f.height, f.blur, f.opacity, f.scale, f.content_scale);
        }
    }

    /// Every frame of every preset must draw, including the blurred ones.
    /// Composition swapchains need an interactive desktop session.
    #[test]
    #[ignore]
    fn all_presets_draw_without_errors() {
        for dark in [false, true] {
            let mut r = Renderer::new(144.0, 0.9, dark).unwrap();
            r.set_error("No microphone");
            let mut scene = Scene::new();
            scene.set_text_widths(r.widths());
            for preset in [
                Preset::DynamicIsland,
                Preset::FluidRise,
                Preset::LiquidExpansion,
                Preset::SonicBloom,
                Preset::OrbitalPulse,
                Preset::MagneticSnap,
            ] {
                for phase in [Phase::Recording, Phase::Transcribing, Phase::Inserted, Phase::Error] {
                    scene.show(phase, preset);
                    for _ in 0..30 {
                        check(&r, &scene.step(1.0 / 60.0, 0.5));
                    }
                }
                scene.hide();
                while scene.visible() {
                    check(&r, &scene.step(1.0 / 60.0, 0.0));
                }
            }
        }
    }

    /// Alpha of the pixel in the middle of the back buffer.
    unsafe fn center_alpha(r: &Renderer) -> u8 {
        let mut dpi = (0.0, 0.0);
        r.screen.GetDpi(&mut dpi.0, &mut dpi.1);
        let size = r.screen.GetPixelSize();
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: r.screen.GetPixelFormat(),
            dpiX: dpi.0,
            dpiY: dpi.1,
            bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let copy = r.dc.CreateBitmap(size, None, 0, &props).unwrap();
        copy.CopyFromBitmap(None, &r.screen, None).unwrap();
        let map = copy.Map(D2D1_MAP_OPTIONS_READ).unwrap();
        let (x, y) = ((CENTER_X * dpi.0 / 96.0) as usize, (CENTER_Y * dpi.1 / 96.0) as usize);
        let a = *map.bits.add(y * map.pitch as usize + x * 4 + 3);
        copy.Unmap().unwrap();
        a
    }

    #[test]
    #[ignore]
    fn blurred_frames_are_visible() {
        let r = Renderer::new(96.0, 0.9, false).unwrap();
        let mut scene = Scene::new();
        scene.set_text_widths(r.widths());
        scene.show(Phase::Recording, Preset::LiquidExpansion);
        let mut bad = 0;
        for i in 0..40 {
            let f = scene.step(1.0 / 60.0, 0.5);
            r.wait();
            check(&r, &f);
            let a = unsafe { center_alpha(&r) };
            r.present().unwrap();
            println!("{i} blur {:.2} opacity {:.2} alpha {a}", f.blur, f.opacity);
            bad += (f.opacity > 0.3 && a < 40) as u32;
        }
        assert_eq!(bad, 0);
    }
}
