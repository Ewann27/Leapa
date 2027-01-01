//! Direct2D + DirectWrite renderer for the layered HUD surfaces.
//!
//! Everything is rendered into a memory DC–bound `ID2D1DCRenderTarget` with a
//! pre-multiplied BGRA (`B8G8R8A8_UNORM` + `D2D1_ALPHA_MODE_PREMULTIPLIED`)
//! pixel format; grayscale text anti-aliasing; the DIB is then pushed with
//! `UpdateLayeredWindow(ULW_ALPHA)`. No WebView2, no GDI text.

use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_LINE_JOIN_ROUND,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1PathGeometry, ID2D1SolidColorBrush,
    ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, IDWriteTextFormat,
    IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC;
use windows::core::{PCWSTR, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::OverlayError;
use crate::layout::{ToastKind, ease_out_cubic};
use crate::theme;

const IDENTITY: Matrix3x2 = Matrix3x2 {
    m11: 1.0,
    m12: 0.0,
    m21: 0.0,
    m22: 1.0,
    m31: 0.0,
    m32: 0.0,
};

const TRANSPARENT: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn d2d_err(what: &str, e: windows::core::Error) -> OverlayError {
    OverlayError::Win32(format!("{what}: {e}"))
}

/// Per-kind pill metrics in physical pixels for a given DPI `scale`.
struct ToastStyle {
    tile: f32,
    vpad: f32,
    pad_l: f32,
    pad_r: f32,
    gap: f32,
    text: f32,
    tile_radius: f32,
    glyph: f32,
}

fn toast_style(kind: &ToastKind, s: f32) -> ToastStyle {
    if kind.is_hero() {
        // Brand Product.dc.html "Clip-saved toast": 32 px tile (radius 7), 23 px
        // mark, 8/20 px horizontal padding, 12 px gap, 15 px text.
        ToastStyle {
            tile: 32.0 * s,
            vpad: 8.0 * s,
            pad_l: 8.0 * s,
            pad_r: 20.0 * s,
            gap: 12.0 * s,
            text: 15.0 * s,
            tile_radius: 7.0 * s,
            glyph: 23.0 * s,
        }
    } else {
        // Compact status pill.
        ToastStyle {
            tile: 24.0 * s,
            vpad: 6.0 * s,
            pad_l: 6.0 * s,
            pad_r: 14.0 * s,
            gap: 8.0 * s,
            text: 13.0 * s,
            tile_radius: 6.0 * s,
            glyph: 18.0 * s,
        }
    }
}

pub(crate) struct OverlayRenderer {
    rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    arc: ID2D1PathGeometry,
    arrow: ID2D1PathGeometry,
    stroke: ID2D1StrokeStyle,
    dwrite: IDWriteFactory,
    family: String,
    family_display: String,
}

impl OverlayRenderer {
    pub(crate) fn new() -> Result<Self, OverlayError> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| d2d_err("D2D1CreateFactory", e))?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt: ID2D1DCRenderTarget = factory
                .CreateDCRenderTarget(&props)
                .map_err(|e| d2d_err("CreateDCRenderTarget", e))?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = rt
                .CreateSolidColorBrush(&theme::rgba(theme::TEXT, 1.0), None)
                .map_err(|e| d2d_err("CreateSolidColorBrush", e))?;
            let arc = build_arc(&factory)?;
            let arrow = build_arrow(&factory)?;
            let sp = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let stroke = factory
                .CreateStrokeStyle(&sp, None)
                .map_err(|e| d2d_err("CreateStrokeStyle", e))?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| d2d_err("DWriteCreateFactory", e))?;
            let family = pick_family(&dwrite, &[theme::FONT_UI, theme::FONT_FALLBACK]);
            let family_display = pick_family(&dwrite, &[theme::FONT_DISPLAY, theme::FONT_FALLBACK]);
            Ok(Self {
                rt,
                brush,
                arc,
                arrow,
                stroke,
                dwrite,
                family,
                family_display,
            })
        }
    }

    /// Interface font family actually installed and in use (`Inter` when
    /// installed, else the `Segoe UI` fallback).
    pub(crate) fn family(&self) -> &str {
        &self.family
    }

    /// Display font family actually installed and in use (`Sora` when
    /// installed, else the `Segoe UI` fallback).
    pub(crate) fn display_family(&self) -> &str {
        &self.family_display
    }

    // --- frame lifecycle ---------------------------------------------------

    /// Bind the renderer to the surface's memory DC, begin a frame and clear it
    /// to fully transparent (premultiplied).
    pub(crate) fn begin_frame(&self, hdc: HDC, w: i32, h: i32) -> Result<(), OverlayError> {
        let rect = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        unsafe {
            self.rt
                .BindDC(hdc, &rect)
                .map_err(|e| d2d_err("BindDC", e))?;
            self.rt.BeginDraw();
            self.rt.SetTransform(&IDENTITY);
            self.rt.Clear(Some(&TRANSPARENT));
        }
        Ok(())
    }

    pub(crate) fn end_frame(&self) -> Result<(), OverlayError> {
        unsafe {
            self.rt
                .EndDraw(None, None)
                .map_err(|e| d2d_err("EndDraw", e))?;
        }
        Ok(())
    }

    fn set_brush(&self, c: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&c);
            self.brush.SetOpacity(1.0);
        }
    }

    // --- primitives --------------------------------------------------------

    pub(crate) fn fill_rect(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: D2D1_COLOR_F,
    ) -> Result<(), OverlayError> {
        self.set_brush(color);
        let rect = D2D_RECT_F {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        unsafe {
            self.rt.FillRectangle(&rect, &self.brush);
        }
        Ok(())
    }

    pub(crate) fn fill_rr(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        color: D2D1_COLOR_F,
    ) -> Result<(), OverlayError> {
        self.set_brush(color);
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.rt.FillRoundedRectangle(&rr, &self.brush);
        }
        Ok(())
    }

    pub(crate) fn fill_circle(
        &self,
        cx: f32,
        cy: f32,
        r: f32,
        color: D2D1_COLOR_F,
    ) -> Result<(), OverlayError> {
        self.set_brush(color);
        let e = D2D1_ELLIPSE {
            point: Vector2 { x: cx, y: cy },
            radiusX: r,
            radiusY: r,
        };
        unsafe {
            self.rt.FillEllipse(&e, &self.brush);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stroke_rr(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        color: D2D1_COLOR_F,
        width: f32,
    ) -> Result<(), OverlayError> {
        self.set_brush(color);
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.rt
                .DrawRoundedRectangle(&rr, &self.brush, width, None::<&ID2D1StrokeStyle>);
        }
        Ok(())
    }

    fn make_layout(
        &self,
        text: &str,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
    ) -> Result<IDWriteTextLayout, OverlayError> {
        self.make_layout_fam(text, size, weight, false)
    }

    fn make_layout_fam(
        &self,
        text: &str,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        display: bool,
    ) -> Result<IDWriteTextLayout, OverlayError> {
        let fmt = self.text_format(display, size, weight)?;
        let units: Vec<u16> = text.encode_utf16().collect();
        let layout = unsafe {
            self.dwrite
                .CreateTextLayout(&units, &fmt, 4096.0, 512.0)
                .map_err(|e| d2d_err("CreateTextLayout", e))?
        };
        unsafe {
            layout
                .SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)
                .map_err(|e| d2d_err("SetWordWrapping", e))?;
        }
        Ok(layout)
    }

    fn text_format(
        &self,
        display: bool,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
    ) -> Result<IDWriteTextFormat, OverlayError> {
        let family = if display {
            &self.family_display
        } else {
            &self.family
        };
        make_text_format(&self.dwrite, family, size, weight).or_else(|_| {
            make_text_format(&self.dwrite, theme::FONT_FALLBACK, size, weight)
                .map_err(|e| d2d_err("CreateTextFormat", e))
        })
    }

    pub(crate) fn measure_text(
        &self,
        text: &str,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
    ) -> Result<(f32, f32), OverlayError> {
        self.measure_text_fam(text, size, weight, false)
    }

    pub(crate) fn measure_text_fam(
        &self,
        text: &str,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        display: bool,
    ) -> Result<(f32, f32), OverlayError> {
        let layout = self.make_layout_fam(text, size, weight, display)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe {
            layout
                .GetMetrics(&mut m)
                .map_err(|e| d2d_err("GetMetrics", e))?;
        }
        Ok((m.width, m.height))
    }

    /// Draw a single line of text with its top-left at `(x, y)`. Returns its
    /// measured `(width, height)`.
    pub(crate) fn draw_text(
        &self,
        text: &str,
        x: f32,
        y: f32,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        color: D2D1_COLOR_F,
    ) -> Result<(f32, f32), OverlayError> {
        self.draw_text_fam(text, x, y, size, weight, color, false)
    }

    /// Like [`draw_text`](Self::draw_text) but picks the display (Sora) or UI
    /// (Inter) family.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_text_fam(
        &self,
        text: &str,
        x: f32,
        y: f32,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        color: D2D1_COLOR_F,
        display: bool,
    ) -> Result<(f32, f32), OverlayError> {
        let layout = self.make_layout_fam(text, size, weight, display)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe {
            layout
                .GetMetrics(&mut m)
                .map_err(|e| d2d_err("GetMetrics", e))?;
            self.set_brush(color);
            self.rt.DrawTextLayout(
                Vector2 { x, y },
                &layout,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
        Ok((m.width, m.height))
    }

    // --- toast pill --------------------------------------------------------

    /// Size of the pill for `kind` at DPI `scale`, derived from the measured
    /// text width (so text never clips).
    pub(crate) fn measure_toast(
        &self,
        kind: &ToastKind,
        scale: f32,
    ) -> Result<(i32, i32), OverlayError> {
        let st = toast_style(kind, scale);
        let (tw, _th) = self.measure_text(&kind.line(), st.text, DWRITE_FONT_WEIGHT_MEDIUM)?;
        let w = (st.pad_l + st.tile + st.gap + tw + st.pad_r)
            .ceil()
            .max(1.0) as i32;
        let h = (st.tile + 2.0 * st.vpad).ceil().max(1.0) as i32;
        Ok((w, h))
    }

    /// Draw a toast pill at `(x, y)` size `(w, h)` with global opacity `alpha`
    /// and confirmation pulse progress `pulse` (0..=1; 1 = finished).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_toast(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        kind: &ToastKind,
        scale: f32,
        alpha: f32,
        pulse: f32,
    ) -> Result<(), OverlayError> {
        if alpha <= 0.001 {
            return Ok(());
        }
        let st = toast_style(kind, scale);
        let radius = h * 0.5;

        // Subtle confirmation pulse on the hero pill: an expanding violet ring
        // that fades out over TOAST_PULSE_MS.
        if kind.is_hero() && pulse < 1.0 {
            let t = ease_out_cubic(pulse);
            let grow = 1.0 + 5.0 * scale * t;
            self.stroke_rr(
                x - grow,
                y - grow,
                w + grow * 2.0,
                h + grow * 2.0,
                radius + grow,
                theme::rgba(theme::VIOLET, (1.0 - t) * 0.55 * alpha),
                1.5 * scale,
            )?;
        }

        // Pill body (#18181D).
        self.fill_rr(x, y, w, h, radius, theme::rgba(theme::PANEL, alpha))?;

        // Accent tile with the Leapa mark. Hero pill: tile eases 0.90 -> 1.0
        // during the confirmation pulse; compact pills keep it static.
        let tile_t = if kind.is_hero() {
            0.90 + 0.10 * ease_out_cubic(pulse)
        } else {
            1.0
        };
        let tw = st.tile * tile_t;
        let tx = x + st.pad_l + (st.tile - tw) * 0.5;
        let ty = y + (h - tw) * 0.5;
        self.fill_rr(
            tx,
            ty,
            tw,
            tw,
            st.tile_radius * tile_t,
            theme::rgba(kind.accent(), alpha),
        )?;

        // Leapa mark in 64-space, scaled into the tile:
        //   arc  M50 42C50 8 14 8 14 40  |  arrow M5 33L14 42L23 33 |  dot (50,53) r5.5
        let k = st.glyph * tile_t / theme::LOGO_VIEWBOX;
        let cx = tx + tw * 0.5;
        let cy = ty + tw * 0.5;
        let m = Matrix3x2 {
            m11: k,
            m12: 0.0,
            m21: 0.0,
            m22: k,
            m31: cx - 32.0 * k,
            m32: cy - 32.0 * k,
        };
        self.set_brush(theme::rgba(theme::TEXT, alpha));
        unsafe {
            self.rt.SetTransform(&m);
            self.rt.DrawGeometry(
                &self.arc,
                &self.brush,
                theme::LOGO_STROKE_TILE,
                &self.stroke,
            );
            self.rt.DrawGeometry(
                &self.arrow,
                &self.brush,
                theme::LOGO_STROKE_TILE,
                &self.stroke,
            );
            let dot = D2D1_ELLIPSE {
                point: Vector2 {
                    x: theme::LOGO_DOT.0,
                    y: theme::LOGO_DOT.1,
                },
                radiusX: theme::LOGO_DOT.2,
                radiusY: theme::LOGO_DOT.2,
            };
            self.rt.FillEllipse(&dot, &self.brush);
            self.rt.SetTransform(&IDENTITY);
        }

        // Single-line text (#F4F4F5, medium, tabular digits).
        let layout = self.make_layout(&kind.line(), st.text, DWRITE_FONT_WEIGHT_MEDIUM)?;
        let mut tm = DWRITE_TEXT_METRICS::default();
        unsafe {
            layout
                .GetMetrics(&mut tm)
                .map_err(|e| d2d_err("GetMetrics", e))?;
            self.set_brush(theme::rgba(theme::TEXT, alpha));
            let origin = Vector2 {
                x: x + st.pad_l + st.tile + st.gap,
                y: y + (h - tm.height) * 0.5,
            };
            self.rt
                .DrawTextLayout(origin, &layout, &self.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        Ok(())
    }
}

impl OverlayRenderer {
    /// Draw the Leapa brand tile full-bleed in a `size`×`size` square: #8B5CF6
    /// rounded tile (radius 7/32 of size) with the white mark centred at 23/32
    /// of the tile. Used for the app / system-tray icon (Slice 3c).
    pub(crate) fn draw_brand_tile(&self, size: f32) -> Result<(), OverlayError> {
        let s = size;
        self.fill_rr(
            0.0,
            0.0,
            s,
            s,
            s * 7.0 / 32.0,
            theme::rgba(theme::VIOLET, 1.0),
        )?;
        let glyph = s * 23.0 / 32.0;
        let k = glyph / theme::LOGO_VIEWBOX;
        let c = s * 0.5;
        let m = Matrix3x2 {
            m11: k,
            m12: 0.0,
            m21: 0.0,
            m22: k,
            m31: c - 32.0 * k,
            m32: c - 32.0 * k,
        };
        self.set_brush(theme::rgba(theme::TEXT, 1.0));
        unsafe {
            self.rt.SetTransform(&m);
            self.rt.DrawGeometry(
                &self.arc,
                &self.brush,
                theme::LOGO_STROKE_TILE,
                &self.stroke,
            );
            self.rt.DrawGeometry(
                &self.arrow,
                &self.brush,
                theme::LOGO_STROKE_TILE,
                &self.stroke,
            );
            let dot = D2D1_ELLIPSE {
                point: Vector2 {
                    x: theme::LOGO_DOT.0,
                    y: theme::LOGO_DOT.1,
                },
                radiusX: theme::LOGO_DOT.2,
                radiusY: theme::LOGO_DOT.2,
            };
            self.rt.FillEllipse(&dot, &self.brush);
            self.rt.SetTransform(&IDENTITY);
        }
        Ok(())
    }
}

fn make_text_format(
    dwrite: &IDWriteFactory,
    family: &str,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> windows::core::Result<IDWriteTextFormat> {
    let fam = wide(family);
    unsafe {
        dwrite.CreateTextFormat(
            PCWSTR(fam.as_ptr()),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("en-us"),
        )
    }
}

/// True when the DirectWrite system font collection actually contains `family`
/// (CreateTextFormat alone succeeds for missing families and silently falls
/// back, so it cannot be used to detect installed fonts).
fn font_exists(dwrite: &IDWriteFactory, family: &str) -> bool {
    unsafe {
        let mut collection: Option<IDWriteFontCollection> = None;
        if dwrite
            .GetSystemFontCollection(&mut collection, false)
            .is_err()
        {
            return false;
        }
        let Some(collection) = collection else {
            return false;
        };
        let fam = wide(family);
        let mut index = 0u32;
        let mut exists = windows::core::BOOL(0);
        if collection
            .FindFamilyName(PCWSTR(fam.as_ptr()), &mut index, &mut exists)
            .is_err()
        {
            return false;
        }
        exists.as_bool()
    }
}

/// First installed family from `candidates`; the last entry is the fallback
/// (Segoe UI ships with Windows).
fn pick_family(dwrite: &IDWriteFactory, candidates: &[&str]) -> String {
    for fam in candidates {
        if font_exists(dwrite, fam)
            && make_text_format(dwrite, fam, 15.0, DWRITE_FONT_WEIGHT_MEDIUM).is_ok()
        {
            return (*fam).to_string();
        }
    }
    candidates
        .last()
        .copied()
        .unwrap_or(theme::FONT_FALLBACK)
        .to_string()
}

fn build_arc(factory: &ID2D1Factory) -> Result<ID2D1PathGeometry, OverlayError> {
    let geo =
        unsafe { factory.CreatePathGeometry() }.map_err(|e| d2d_err("CreatePathGeometry", e))?;
    let [(x0, y0), (c1x, c1y), (c2x, c2y), (x3, y3)] = theme::LOGO_ARC;
    unsafe {
        let sink = geo.Open().map_err(|e| d2d_err("PathGeometry::Open", e))?;
        sink.BeginFigure(Vector2 { x: x0, y: y0 }, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: Vector2 { x: c1x, y: c1y },
            point2: Vector2 { x: c2x, y: c2y },
            point3: Vector2 { x: x3, y: y3 },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()
            .map_err(|e| d2d_err("GeometrySink::Close", e))?;
    }
    Ok(geo)
}

fn build_arrow(factory: &ID2D1Factory) -> Result<ID2D1PathGeometry, OverlayError> {
    let geo =
        unsafe { factory.CreatePathGeometry() }.map_err(|e| d2d_err("CreatePathGeometry", e))?;
    let [(x0, y0), (x1, y1), (x2, y2)] = theme::LOGO_ARROW;
    unsafe {
        let sink = geo.Open().map_err(|e| d2d_err("PathGeometry::Open", e))?;
        sink.BeginFigure(Vector2 { x: x0, y: y0 }, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddLine(Vector2 { x: x1, y: y1 });
        sink.AddLine(Vector2 { x: x2, y: y2 });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()
            .map_err(|e| d2d_err("GeometrySink::Close", e))?;
    }
    Ok(geo)
}

/// Font weights used by the HUD (re-exported so callers don't depend on DirectWrite types).
#[allow(dead_code)]
pub(crate) const WEIGHT_UI_MEDIUM: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT_MEDIUM;
#[allow(dead_code)]
pub(crate) const WEIGHT_UI_SEMIBOLD: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT_SEMI_BOLD;
#[allow(dead_code)]
pub(crate) const WEIGHT_UI_NORMAL: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT_NORMAL;
