use std::collections::HashMap;
use std::f32::consts::PI;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget,
    ID2D1Factory, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject,
};
use windows_numerics::Vector2;
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWriteCreateFactory,
    IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, ULW_ALPHA, UpdateLayeredWindow};
use windows::core::w;

use crate::state::DockRenderModel;

const ICON_CODEX: &[u8] = include_bytes!("../../../assets/icons/openai-official-ios-icon.png");
const ICON_CLAUDE: &[u8] = include_bytes!("../../../assets/icons/claude-icon-rounded.png");
const ICON_AGY: &[u8] = include_bytes!("../../../assets/icons/antigravity-official-icon.png");
const ICON_GROK: &[u8] = include_bytes!("../../../assets/icons/grok-official-icon.png");
const ICON_CURSOR: &[u8] = include_bytes!("../../../assets/icons/cursor-official-icon.png");
const ICON_DEEPSEEK: &[u8] = include_bytes!("../../../assets/icons/deepseek-whale-icon.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockHitZone {
    CollapseToggle,
    Accounts,
    Overflow,
    Router,
    System,
    Rate,
}

#[derive(Debug, Clone, Copy)]
pub struct HitRect {
    pub zone: DockHitZone,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

pub struct DockRenderer {
    d2d: ID2D1Factory,
    _dwrite: IDWriteFactory,
    rt: Option<ID2D1DCRenderTarget>,
    stroke_round: ID2D1StrokeStyle,
    font_rate: IDWriteTextFormat,
    font_unit: IDWriteTextFormat,
    font_pct: IDWriteTextFormat,
    font_badge: IDWriteTextFormat,
    icons: HashMap<&'static str, ID2D1Bitmap>,
    pub hit_zones: Vec<HitRect>,
}

impl DockRenderer {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let stroke_round = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    ..Default::default()
                },
                None,
            )?;
            let mk_font = |size: f32, weight| -> windows::core::Result<IDWriteTextFormat> {
                let f = dwrite.CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-US"),
                )?;
                let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                Ok(f)
            };
            let font_rate = mk_font(12.5, DWRITE_FONT_WEIGHT_BOLD)?;
            let font_unit = mk_font(8.5, DWRITE_FONT_WEIGHT_REGULAR)?;
            let font_pct = mk_font(8.5, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
            let font_badge = mk_font(9.5, DWRITE_FONT_WEIGHT_BOLD)?;
            Ok(Self {
                d2d,
                _dwrite: dwrite,
                rt: None,
                stroke_round,
                font_rate,
                font_unit,
                font_pct,
                font_badge,
                icons: HashMap::new(),
                hit_zones: Vec::new(),
            })
        }
    }

    pub fn logical_width(model: &DockRenderModel) -> i32 {
        if model.collapsed {
            let router_w = if model.router_enabled { 20 } else { 0 };
            return (24 + router_w + 62).max(96);
        }
        let rings = model.visible_rings.len() as i32;
        let overflow_w = if model.hidden_ring_count > 0 || model.show_collapse_overflow {
            30
        } else {
            0
        };
        let accounts_w = if rings > 0 || overflow_w > 0 {
            rings * 34 + overflow_w + 10
        } else {
            0
        };
        let router_w = if model.router_enabled { 46 } else { 0 };
        let sys_w = if model.show_system { 42 } else { 0 };
        let rate_w = 64;
        (26 + accounts_w + router_w + sys_w + rate_w).max(132)
    }

    pub fn hit_test(&self, logical_x: f32, logical_y: f32) -> Option<DockHitZone> {
        for r in &self.hit_zones {
            if logical_x >= r.left && logical_x <= r.right && logical_y >= r.top && logical_y <= r.bottom {
                return Some(r.zone);
            }
        }
        None
    }

    pub fn paint(&mut self, hwnd: HWND, dpi: u32, model: &DockRenderModel) {
        let mut rc = RECT::default();
        unsafe {
            if GetClientRect(hwnd, &mut rc).is_err() {
                return;
            }
        }
        let pw = (rc.right - rc.left).max(1) as u32;
        let ph = (rc.bottom - rc.top).max(1) as u32;

        if self.rt.is_none() {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi as f32,
                dpiY: dpi as f32,
                usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            if let Ok(rt) = unsafe { self.d2d.CreateDCRenderTarget(&props) } {
                self.icons = load_icon_bitmaps(&rt);
                self.rt = Some(rt);
            } else {
                return;
            }
        }

        let scale = (dpi as f32 / 96.0).max(1.0);
        let lw = pw as f32 / scale;
        let lh = ph as f32 / scale;
        self.hit_zones.clear();

        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return;
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                let _ = ReleaseDC(None, screen_dc);
                return;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: pw as i32,
                    biHeight: -(ph as i32), // top-down 32bpp BGRA
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let Ok(hbm) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return;
            };
            let old_obj = SelectObject(mem_dc, hbm.into());
            let bind_rc = RECT { left: 0, top: 0, right: pw as i32, bottom: ph as i32 };

            let draw_ok = if let Some(rt) = self.rt.as_ref() {
                if rt.BindDC(mem_dc, &bind_rc).is_ok() {
                    rt.SetDpi(dpi as f32, dpi as f32);
                    rt.BeginDraw();
                    // Transparent corners so UpdateLayeredWindow blends smoothly into Win11 taskbar!
                    rt.Clear(Some(&rgba(0, 0, 0, 0.0)));

                    // Frosted translucent rounded glass pill backdrop honoring user backgroundPalette
                    let pill = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: 0.75, top: 1.0, right: lw - 0.75, bottom: lh - 1.0 },
                        radiusX: 9.0,
                        radiusY: 9.0,
                    };
                    let (bg_col, border_col) = palette_colors(&model.palette);
                    if let Ok(bg) = rt.CreateSolidColorBrush(&bg_col, None) {
                        rt.FillRoundedRectangle(&pill, &bg);
                    }
                    if let Ok(border) = rt.CreateSolidColorBrush(&border_col, None) {
                        rt.DrawRoundedRectangle(&pill, &border, 1.0, None);
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if !draw_ok {
                SelectObject(mem_dc, old_obj);
                let _ = DeleteObject(hbm.into());
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                self.rt = None;
                self.icons.clear();
                return;
            }

            let rt = self.rt.as_ref().unwrap();

            let mut x = 6.0f32;
            let cy = lh / 2.0;

            // 0) Compact collapse/expand toggle chevron (« / »)
            let tog_l = x;
            let tog_r = tog_l + 16.0;
            if model.hovered_zone == Some(DockHitZone::CollapseToggle) {
                let hr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: tog_l, top: 6.0, right: tog_r, bottom: lh - 6.0 },
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                if let Ok(hb) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.12), None) {
                    rt.FillRoundedRectangle(&hr, &hb);
                }
            }
            let chevron: Vec<u16> = (if model.collapsed { "»" } else { "«" }).encode_utf16().collect();
            if let Ok(tb) = rt.CreateSolidColorBrush(&rgba(168, 178, 196, 0.85), None) {
                rt.DrawText(
                    &chevron,
                    &self.font_badge,
                    &D2D_RECT_F { left: tog_l, top: 0.0, right: tog_r, bottom: lh },
                    &tb,
                    windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            self.hit_zones.push(HitRect {
                zone: DockHitZone::CollapseToggle,
                left: 0.0,
                top: 0.0,
                right: tog_r + 2.0,
                bottom: lh,
            });
            x = tog_r + 3.0;

            if model.collapsed {
                // Ultra-compact collapsed pill: [»] [Router dot] [live tok/s]
                if model.router_enabled {
                    let dot_col = match model.router_state.as_str() {
                        "running" => rgba(91, 212, 170, 1.0),
                        "queued" => rgba(96, 165, 250, 1.0),
                        "idle" => rgba(148, 163, 184, 0.7),
                        _ => rgba(248, 113, 113, 0.9),
                    };
                    if let Ok(b) = rt.CreateSolidColorBrush(&dot_col, None) {
                        rt.FillEllipse(
                            &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                                point: Vector2 { X: x + 6.0, Y: cy },
                                radiusX: 4.0,
                                radiusY: 4.0,
                            },
                            &b,
                        );
                    }
                    self.hit_zones.push(HitRect {
                        zone: DockHitZone::Router,
                        left: x,
                        top: 0.0,
                        right: x + 14.0,
                        bottom: lh,
                    });
                    x += 16.0;
                }
                let rate_left = x;
                let rate_right = (lw - 6.0).max(rate_left + 44.0);
                let active = model.tok_per_sec.is_some_and(|v| v > 0.05);
                let rate_txt: Vec<u16> = match model.tok_per_sec {
                    Some(v) if v >= 100.0 => format!("{:.0}", v).encode_utf16().collect(),
                    Some(v) if v > 0.0 => format!("{:.1}", v).encode_utf16().collect(),
                    Some(_) => "0.0".encode_utf16().collect(),
                    None => "—".encode_utf16().collect(),
                };
                let rate_col = if active { rgba(124, 232, 192, 1.0) } else { rgba(162, 172, 190, 0.78) };
                if let Ok(rb) = rt.CreateSolidColorBrush(&rate_col, None) {
                    rt.DrawText(
                        &rate_txt,
                        &self.font_rate,
                        &D2D_RECT_F { left: rate_left, top: 3.0, right: rate_right, bottom: cy + 5.0 },
                        &rb,
                        windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
                let unit_txt: Vec<u16> = "tok/s".encode_utf16().collect();
                if let Ok(ub) = rt.CreateSolidColorBrush(&rgba(148, 163, 184, 0.75), None) {
                    rt.DrawText(
                        &unit_txt,
                        &self.font_unit,
                        &D2D_RECT_F { left: rate_left, top: cy + 3.0, right: rate_right, bottom: lh - 2.0 },
                        &ub,
                        windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
                self.hit_zones.push(HitRect {
                    zone: DockHitZone::Rate,
                    left: rate_left,
                    top: 0.0,
                    right: lw,
                    bottom: lh,
                });
            } else {
            // 1) Account Quota Rings
            let acc_left = x;
            for ring in &model.visible_rings {
                let cx = x + 15.0;
                let r_cy = cy + 3.5;
                let rad = 11.0;
                // Track
                if let Ok(track) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.12), None) {
                    rt.DrawEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: Vector2 { X: cx, Y: r_cy },
                            radiusX: rad,
                            radiusY: rad,
                        },
                        &track,
                        2.3,
                        None,
                    );
                }
                // Progress Arc
                if let Some(rem) = ring.remaining_percent {
                    let frac = (rem / 100.0).clamp(0.0, 1.0) as f32;
                    let col = if rem <= 10.0 {
                        rgba(248, 113, 113, 1.0)
                    } else if rem <= 30.0 {
                        rgba(232, 185, 92, 1.0)
                    } else {
                        parse_hex_color(&ring.accent)
                    };
                    if let Ok(arc_brush) = rt.CreateSolidColorBrush(&col, None) {
                        if frac >= 0.995 {
                            rt.DrawEllipse(
                                &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                                    point: Vector2 { X: cx, Y: r_cy },
                                    radiusX: rad,
                                    radiusY: rad,
                                },
                                &arc_brush,
                                2.4,
                                None,
                            );
                        } else if frac > 0.01 {
                            draw_arc(&self.d2d, rt, cx, r_cy, rad, frac, &arc_brush, &self.stroke_round);
                        }
                    }
                    // Tiny percentage label above ring
                    let pct_str: Vec<u16> = format!("{:.0}%", rem).encode_utf16().collect();
                    if let Ok(txt) = rt.CreateSolidColorBrush(&rgba(226, 232, 240, 0.92), None) {
                        rt.DrawText(
                            &pct_str,
                            &self.font_pct,
                            &D2D_RECT_F { left: cx - 16.0, top: 1.0, right: cx + 16.0, bottom: 11.5 },
                            &txt,
                            windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
                // Official provider icon inside ring
                if let Some(bmp) = self.icons.get(ring.provider.as_str()) {
                    let s = 12.0;
                    rt.DrawBitmap(
                        bmp,
                        Some(&D2D_RECT_F {
                            left: cx - s / 2.0,
                            top: r_cy - s / 2.0,
                            right: cx + s / 2.0,
                            bottom: r_cy + s / 2.0,
                        }),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
                x += 34.0;
            }
            if !model.visible_rings.is_empty() {
                self.hit_zones.push(HitRect {
                    zone: DockHitZone::Accounts,
                    left: acc_left,
                    top: 0.0,
                    right: x,
                    bottom: lh,
                });
            }

            // +N overflow expand OR ‹ collapse chip
            if model.hidden_ring_count > 0 || model.show_collapse_overflow {
                let chip_l = x + 1.0;
                let chip_r = chip_l + 24.0;
                let chip = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: chip_l, top: cy - 9.0, right: chip_r, bottom: cy + 9.0 },
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                let bg_alpha = if model.hovered_zone == Some(DockHitZone::Overflow) { 0.18 } else { 0.08 };
                if let Ok(fill) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, bg_alpha), None) {
                    rt.FillRoundedRectangle(&chip, &fill);
                }
                let lbl: Vec<u16> = if model.hidden_ring_count > 0 {
                    format!("+{}", model.hidden_ring_count).encode_utf16().collect()
                } else {
                    "‹".encode_utf16().collect()
                };
                if let Ok(txt) = rt.CreateSolidColorBrush(&rgba(226, 232, 240, 0.92), None) {
                    rt.DrawText(
                        &lbl,
                        &self.font_badge,
                        &chip.rect,
                        &txt,
                        windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
                self.hit_zones.push(HitRect {
                    zone: DockHitZone::Overflow,
                    left: chip_l,
                    top: 0.0,
                    right: chip_r + 2.0,
                    bottom: lh,
                });
                x = chip_r + 6.0;
            }

            // Divider helper
            let draw_div = |x_pos: f32| {
                if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.12), None) {
                    rt.DrawLine(
                        Vector2 { X: x_pos, Y: 8.0 },
                        Vector2 { X: x_pos, Y: lh - 8.0 },
                        &div,
                        1.0,
                        None,
                    );
                }
            };

            // 2) Router status badge
            if model.router_enabled {
                if x > 10.0 {
                    draw_div(x);
                    x += 6.0;
                }
                let r_left = x;
                let dot_col = match model.router_state.as_str() {
                    "running" => rgba(91, 212, 170, 1.0),
                    "queued" => rgba(96, 165, 250, 1.0),
                    "idle" => rgba(148, 163, 184, 0.7),
                    _ => rgba(248, 113, 113, 0.9),
                };
                if let Ok(b) = rt.CreateSolidColorBrush(&dot_col, None) {
                    rt.FillEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: Vector2 { X: x + 7.0, Y: cy },
                            radiusX: 4.5,
                            radiusY: 4.5,
                        },
                        &b,
                    );
                }
                let q_str: Vec<u16> = if model.router_queued > 0 {
                    format!("{}", model.router_queued).encode_utf16().collect()
                } else {
                    "R".encode_utf16().collect()
                };
                if let Ok(txt) = rt.CreateSolidColorBrush(&rgba(235, 240, 248, 0.95), None) {
                    rt.DrawText(
                        &q_str,
                        &self.font_badge,
                        &D2D_RECT_F { left: x + 13.0, top: cy - 9.0, right: x + 36.0, bottom: cy + 9.0 },
                        &txt,
                        windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
                x += 38.0;
                self.hit_zones.push(HitRect {
                    zone: DockHitZone::Router,
                    left: r_left,
                    top: 0.0,
                    right: x,
                    bottom: lh,
                });
            }

            // 3) System Mini-Bars (CPU, RAM, Net)
            if model.show_system {
                if x > 10.0 {
                    draw_div(x);
                    x += 6.0;
                }
                let s_left = x;
                let bars = [
                    (model.cpu_pct.unwrap_or(0.0), rgba(96, 165, 250, 1.0)),
                    (model.mem_pct.unwrap_or(0.0), rgba(167, 150, 248, 1.0)),
                    (model.net_pct.unwrap_or(0.0), rgba(91, 212, 170, 1.0)),
                ];
                let bar_h = lh - 14.0;
                let bar_top = 7.0;
                for (pct, col) in bars {
                    let rail = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: x, top: bar_top, right: x + 5.0, bottom: bar_top + bar_h },
                        radiusX: 2.0,
                        radiusY: 2.0,
                    };
                    if let Ok(rb) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.12), None) {
                        rt.FillRoundedRectangle(&rail, &rb);
                    }
                    let fh = (bar_h * (pct as f32 / 100.0).clamp(0.08, 1.0)).max(2.0);
                    let fill = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: x,
                            top: bar_top + bar_h - fh,
                            right: x + 5.0,
                            bottom: bar_top + bar_h,
                        },
                        radiusX: 2.0,
                        radiusY: 2.0,
                    };
                    if let Ok(fb) = rt.CreateSolidColorBrush(&col, None) {
                        rt.FillRoundedRectangle(&fill, &fb);
                    }
                    x += 9.0;
                }
                self.hit_zones.push(HitRect {
                    zone: DockHitZone::System,
                    left: s_left,
                    top: 0.0,
                    right: x + 4.0,
                    bottom: lh,
                });
                x += 6.0;
            }

            // 4) Live True Sliding-Window tok/s Readout
            if x > 10.0 {
                draw_div(x);
                x += 4.0;
            }
            let rate_left = x;
            let rate_right = (lw - 6.0).max(rate_left + 48.0);
            let active = model.tok_per_sec.is_some_and(|v| v > 0.05);
            let rate_txt: Vec<u16> = match model.tok_per_sec {
                Some(v) if v >= 1000.0 => format!("{:.0}", v).encode_utf16().collect(),
                Some(v) if v >= 100.0 => format!("{:.0}", v).encode_utf16().collect(),
                Some(v) if v > 0.0 => format!("{:.1}", v).encode_utf16().collect(),
                Some(_) => "0.0".encode_utf16().collect(),
                None => "—".encode_utf16().collect(),
            };
            let rate_col = if active {
                rgba(124, 232, 192, 1.0)
            } else {
                rgba(162, 172, 190, 0.78)
            };
            if let Ok(rb) = rt.CreateSolidColorBrush(&rate_col, None) {
                rt.DrawText(
                    &rate_txt,
                    &self.font_rate,
                    &D2D_RECT_F { left: rate_left, top: 3.0, right: rate_right, bottom: cy + 4.0 },
                    &rb,
                    windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            let unit: Vec<u16> = "tok/s".encode_utf16().collect();
            if let Ok(ub) = rt.CreateSolidColorBrush(&rgba(130, 140, 160, 0.9), None) {
                rt.DrawText(
                    &unit,
                    &self.font_unit,
                    &D2D_RECT_F { left: rate_left, top: cy + 2.0, right: rate_right, bottom: lh - 2.0 },
                    &ub,
                    windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            self.hit_zones.push(HitRect {
                zone: DockHitZone::Rate,
                left: rate_left,
                top: 0.0,
                right: lw,
                bottom: lh,
            });
            }

            let end_ok = rt.EndDraw(None, None).is_ok();
            if end_ok {
                let sz = SIZE { cx: pw as i32, cy: ph as i32 };
                let src = POINT { x: 0, y: 0 };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = UpdateLayeredWindow(
                    hwnd,
                    Some(screen_dc),
                    None,
                    Some(&sz),
                    Some(mem_dc),
                    Some(&src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
            } else {
                self.rt = None;
                self.icons.clear();
            }
            SelectObject(mem_dc, old_obj);
            let _ = DeleteObject(hbm.into());
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
        }
    }
}

fn draw_arc(
    factory: &ID2D1Factory,
    rt: &ID2D1DCRenderTarget,
    cx: f32,
    cy: f32,
    r: f32,
    frac: f32,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    stroke: &ID2D1StrokeStyle,
) {
    unsafe {
        let Ok(geo) = factory.CreatePathGeometry() else { return };
        let Ok(sink) = geo.Open() else { return };
        let start_angle = -PI / 2.0;
        let end_angle = start_angle + frac * 2.0 * PI;
        let p0 = Vector2 {
            X: cx + r * start_angle.cos(),
            Y: cy + r * start_angle.sin(),
        };
        let p1 = Vector2 {
            X: cx + r * end_angle.cos(),
            Y: cy + r * end_angle.sin(),
        };
        sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: p1,
            size: D2D_SIZE_F { width: r, height: r },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if frac > 0.5 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        let _ = sink.Close();
        rt.DrawGeometry(&geo, brush, 2.4, stroke);
    }
}

fn load_icon_bitmaps(rt: &ID2D1DCRenderTarget) -> HashMap<&'static str, ID2D1Bitmap> {
    let mut map = HashMap::new();
    let entries: &[(&'static str, &[u8])] = &[
        ("codex", ICON_CODEX),
        ("claude", ICON_CLAUDE),
        ("antigravity", ICON_AGY),
        ("grok", ICON_GROK),
        ("cursor", ICON_CURSOR),
        ("deepseek", ICON_DEEPSEEK),
    ];
    for &(name, bytes) in entries {
        if let Some(bmp) = decode_png_to_d2d(rt, bytes) {
            map.insert(name, bmp);
        }
    }
    map
}

fn decode_png_to_d2d(rt: &ID2D1DCRenderTarget, bytes: &[u8]) -> Option<ID2D1Bitmap> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let w = info.width;
    let h = info.height;
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    match info.color_type {
        png::ColorType::Rgba => {
            for px in buf[..info.buffer_size()].chunks_exact(4) {
                let a = px[3] as u32;
                bgra.push(((px[2] as u32 * a) / 255) as u8);
                bgra.push(((px[1] as u32 * a) / 255) as u8);
                bgra.push(((px[0] as u32 * a) / 255) as u8);
                bgra.push(px[3]);
            }
        }
        png::ColorType::Rgb => {
            for px in buf[..info.buffer_size()].chunks_exact(3) {
                bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
        }
        _ => return None,
    }
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    unsafe {
        rt.CreateBitmap(
            D2D_SIZE_U { width: w, height: h },
            Some(bgra.as_ptr() as *const _),
            w * 4,
            &props,
        )
        .ok()
    }
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn palette_colors(palette: &str) -> (D2D1_COLOR_F, D2D1_COLOR_F) {
    match palette.trim().to_ascii_lowercase().as_str() {
        "midnight" => (rgba(15, 20, 34, 0.92), rgba(147, 197, 253, 0.16)),
        "slate" => (rgba(28, 33, 44, 0.90), rgba(255, 255, 255, 0.15)),
        "obsidian" => (rgba(10, 11, 14, 0.94), rgba(255, 255, 255, 0.12)),
        "frost" => (rgba(36, 42, 54, 0.80), rgba(255, 255, 255, 0.22)),
        _ => (rgba(20, 23, 32, 0.90), rgba(255, 255, 255, 0.14)), // graphite
    }
}

fn parse_hex_color(hex: &str) -> D2D1_COLOR_F {
    let h = hex.trim_start_matches('#');
    if h.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        ) {
            return rgba(r, g, b, 1.0);
        }
    }
    rgba(91, 212, 170, 1.0)
}
