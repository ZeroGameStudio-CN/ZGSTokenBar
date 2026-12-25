use std::collections::HashMap;
use std::f32::consts::PI;

use chrono::{DateTime, Utc};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1CreateFactory, ID2D1Bitmap,
    ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP,
    HDC, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, ULW_ALPHA, UpdateLayeredWindow};
use windows::core::w;
use windows_numerics::Vector2;
use zgs_core::providers::QuotaWindow;

use crate::state::{DockRenderModel, DockRingItem};

const ICON_CODEX: &[u8] = include_bytes!("../../../assets/icons/openai-official-ios-icon.png");
const ICON_CLAUDE: &[u8] = include_bytes!("../../../assets/icons/claude-icon-rounded.png");
const ICON_AGY: &[u8] = include_bytes!("../../../assets/icons/antigravity-official-icon.png");
const ICON_GROK: &[u8] = include_bytes!("../../../assets/icons/grok-official-icon.png");
const ICON_CURSOR: &[u8] = include_bytes!("../../../assets/icons/cursor-official-icon.png");
const ICON_DEEPSEEK: &[u8] = include_bytes!("../../../assets/icons/deepseek-whale-icon.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DockHitZone {
    CollapseToggle,
    Ring(usize),
    Overflow,
    Router,
    System,
    Rate,
    Background,
}

impl DockHitZone {
    pub fn is_interactive(self) -> bool {
        !matches!(self, Self::Background)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HitRect {
    pub zone: DockHitZone,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

#[derive(Debug, Clone)]
pub struct BlockLayout {
    pub id: String,
    pub left: f32,
    pub right: f32,
}

#[derive(Debug, Clone, Default)]
pub struct DockLayout {
    pub logical_width: i32,
    pub collapse_rect: (f32, f32),
    pub blocks: Vec<BlockLayout>,
    pub ring_rects: Vec<(usize, f32, f32)>,
    pub overflow_rect: Option<(f32, f32)>,
    pub dividers: Vec<f32>,
    pub hit_zones: Vec<HitRect>,
}

impl DockLayout {
    /// Single source of truth for Dock width, block order (`dockBlockOrder`), dividers, and hit rects.
    pub fn compute(model: &DockRenderModel, logical_height: f32) -> Self {
        let mut layout = Self::default();
        let lh = logical_height;
        let mut x = 6.0f32;

        // Always keep collapse toggle (« / ») pinned on the left.
        let tog_l = x;
        let tog_r = tog_l + 16.0;
        layout.collapse_rect = (tog_l, tog_r);
        layout.hit_zones.push(HitRect {
            zone: DockHitZone::CollapseToggle,
            left: 0.0,
            top: 0.0,
            right: tog_r + 2.0,
            bottom: lh,
        });
        x = tog_r + 3.0;

        if model.collapsed {
            if model.router_enabled {
                let r_l = x;
                let r_r = x + 16.0;
                layout.blocks.push(BlockLayout {
                    id: "router".into(),
                    left: r_l,
                    right: r_r,
                });
                layout.hit_zones.push(HitRect {
                    zone: DockHitZone::Router,
                    left: r_l,
                    top: 0.0,
                    right: r_r,
                    bottom: lh,
                });
                x = r_r + 2.0;
            }
            let rate_l = x;
            let rate_r = rate_l + 60.0;
            layout.blocks.push(BlockLayout {
                id: "rate".into(),
                left: rate_l,
                right: rate_r,
            });
            layout.hit_zones.push(HitRect {
                zone: DockHitZone::Rate,
                left: rate_l,
                top: 0.0,
                right: rate_r + 6.0,
                bottom: lh,
            });
            layout.logical_width = (rate_r + 6.0).ceil() as i32;
            return layout;
        }

        let mut drew_any_block = false;
        let order: Vec<&str> = if model.block_order.is_empty() {
            vec!["accounts", "router", "system", "rate"]
        } else {
            model.block_order.iter().map(|s| s.as_str()).collect()
        };

        for block in order {
            let has_content = match block {
                "accounts" => {
                    !model.visible_rings.is_empty()
                        || model.hidden_ring_count > 0
                        || model.show_collapse_overflow
                }
                "router" => model.router_enabled,
                "system" => model.show_system,
                "rate" => true,
                _ => false,
            };
            if !has_content {
                continue;
            }
            if drew_any_block {
                layout.dividers.push(x + 2.0);
                x += 8.0;
            }
            drew_any_block = true;
            let b_left = x;

            match block {
                "accounts" => {
                    for idx in 0..model.visible_rings.len() {
                        let rl = x;
                        let rr = x + 34.0;
                        layout.ring_rects.push((idx, rl, rr));
                        layout.hit_zones.push(HitRect {
                            zone: DockHitZone::Ring(idx),
                            left: rl,
                            top: 0.0,
                            right: rr,
                            bottom: lh,
                        });
                        x = rr;
                    }
                    if model.hidden_ring_count > 0 || model.show_collapse_overflow {
                        let cl = x + 2.0;
                        let cr = cl + 24.0;
                        layout.overflow_rect = Some((cl, cr));
                        layout.hit_zones.push(HitRect {
                            zone: DockHitZone::Overflow,
                            left: cl,
                            top: 0.0,
                            right: cr + 2.0,
                            bottom: lh,
                        });
                        x = cr + 4.0;
                    }
                }
                "router" => {
                    let rr = x + 38.0;
                    layout.hit_zones.push(HitRect {
                        zone: DockHitZone::Router,
                        left: b_left,
                        top: 0.0,
                        right: rr,
                        bottom: lh,
                    });
                    x = rr;
                }
                "system" => {
                    let bars = if model.disk_pct.is_some() { 4 } else { 3 };
                    let sr = x + (bars as f32 * 8.0) + 4.0;
                    layout.hit_zones.push(HitRect {
                        zone: DockHitZone::System,
                        left: b_left,
                        top: 0.0,
                        right: sr,
                        bottom: lh,
                    });
                    x = sr;
                }
                "rate" => {
                    let rr = x + 58.0;
                    layout.hit_zones.push(HitRect {
                        zone: DockHitZone::Rate,
                        left: b_left,
                        top: 0.0,
                        right: rr + 4.0,
                        bottom: lh,
                    });
                    x = rr;
                }
                _ => {}
            }
            layout.blocks.push(BlockLayout {
                id: block.to_string(),
                left: b_left,
                right: x,
            });
        }

        layout.logical_width = (x + 6.0).ceil().max(116.0) as i32;
        layout
    }

    pub fn hit_test(&self, logical_x: f32, logical_y: f32) -> DockHitZone {
        for r in &self.hit_zones {
            if logical_x >= r.left
                && logical_x <= r.right
                && logical_y >= r.top
                && logical_y <= r.bottom
            {
                return r.zone;
            }
        }
        DockHitZone::Background
    }

    pub fn zone_rect(&self, target: DockHitZone) -> Option<(f32, f32)> {
        self.hit_zones
            .iter()
            .find(|r| r.zone == target)
            .map(|r| (r.left, r.right))
    }
}

/// Reusable offscreen 32bpp premultiplied BGRA surface for zero-churn `UpdateLayeredWindow`.
struct CachedSurface {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    width: u32,
    height: u32,
}

impl CachedSurface {
    fn ensure(&mut self, screen_dc: HDC, w: u32, h: u32) -> bool {
        if self.width == w && self.height == h && !self.mem_dc.is_invalid() {
            return true;
        }
        self.release();
        unsafe {
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                return false;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let Ok(hbm) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(mem_dc);
                return false;
            };
            let old_obj = SelectObject(mem_dc, hbm.into());
            self.mem_dc = mem_dc;
            self.bitmap = hbm;
            self.old_obj = old_obj;
            self.width = w;
            self.height = h;
            true
        }
    }

    fn release(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_obj.is_invalid() {
                    SelectObject(self.mem_dc, self.old_obj);
                }
                if !self.bitmap.is_invalid() {
                    let _ = DeleteObject(self.bitmap.into());
                }
                let _ = DeleteDC(self.mem_dc);
            }
        }
        self.mem_dc = HDC::default();
        self.bitmap = HBITMAP::default();
        self.old_obj = HGDIOBJ::default();
        self.width = 0;
        self.height = 0;
    }
}

impl Default for CachedSurface {
    fn default() -> Self {
        Self {
            mem_dc: HDC::default(),
            bitmap: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
            width: 0,
            height: 0,
        }
    }
}

impl Drop for CachedSurface {
    fn drop(&mut self) {
        self.release();
    }
}

pub struct DockRenderer {
    d2d: ID2D1Factory,
    _dwrite: IDWriteFactory,
    rt: Option<ID2D1DCRenderTarget>,
    surface: CachedSurface,
    stroke_round: ID2D1StrokeStyle,
    font_rate: IDWriteTextFormat,
    font_unit: IDWriteTextFormat,
    font_pct: IDWriteTextFormat,
    font_badge: IDWriteTextFormat,
    icons: HashMap<&'static str, ID2D1Bitmap>,
    pub layout: DockLayout,
    last_frame_sig: u64,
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
                surface: CachedSurface::default(),
                stroke_round,
                font_rate,
                font_unit,
                font_pct,
                font_badge,
                icons: HashMap::new(),
                layout: DockLayout::default(),
                last_frame_sig: 0,
            })
        }
    }

    pub fn logical_width(model: &DockRenderModel) -> i32 {
        DockLayout::compute(model, 40.0).logical_width
    }

    pub fn hit_test(&self, logical_x: f32, logical_y: f32) -> DockHitZone {
        self.layout.hit_test(logical_x, logical_y)
    }

    pub fn invalidate_cache(&mut self) {
        self.last_frame_sig = 0;
    }

    pub fn paint(&mut self, hwnd: HWND, dpi: u32, model: &DockRenderModel) -> bool {
        let mut rc = RECT::default();
        unsafe {
            if GetClientRect(hwnd, &mut rc).is_err() {
                return false;
            }
        }
        let pw = (rc.right - rc.left).max(1) as u32;
        let ph = (rc.bottom - rc.top).max(1) as u32;
        let sig = compute_dock_frame_sig(model, pw, ph, dpi);
        if sig == self.last_frame_sig && sig != 0 {
            return false;
        }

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
                return false;
            }
        }

        let scale = (dpi as f32 / 96.0).max(1.0);
        let lw = pw as f32 / scale;
        let lh = ph as f32 / scale;
        let layout = DockLayout::compute(model, lh);

        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return false;
            }
            if !self.surface.ensure(screen_dc, pw, ph) {
                let _ = ReleaseDC(None, screen_dc);
                return false;
            }
            let bind_rc = RECT {
                left: 0,
                top: 0,
                right: pw as i32,
                bottom: ph as i32,
            };

            let draw_ok = if let Some(rt) = self.rt.as_ref() {
                if rt.BindDC(self.surface.mem_dc, &bind_rc).is_ok() {
                    rt.SetDpi(dpi as f32, dpi as f32);
                    rt.BeginDraw();
                    rt.Clear(Some(&rgba(0, 0, 0, 0.0)));
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if !draw_ok {
                let _ = ReleaseDC(None, screen_dc);
                self.rt = None;
                self.icons.clear();
                return false;
            }

            let rt = self.rt.as_ref().unwrap();
            let cy = lh / 2.0;

            // Frosted translucent rounded glass pill honoring user backgroundPalette
            let pill = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 0.75,
                    top: 1.0,
                    right: lw - 0.75,
                    bottom: lh - 1.0,
                },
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

            let draw_zone_hl = |l: f32, r: f32, zone: DockHitZone| {
                let alpha = if model.pressed_zone == Some(zone) {
                    0.20
                } else if model.hovered_zone == Some(zone) {
                    0.11
                } else {
                    0.0
                };
                if alpha > 0.0 {
                    let hr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: l + 1.0,
                            top: 3.5,
                            right: (r - 1.0).max(l + 4.0),
                            bottom: lh - 3.5,
                        },
                        radiusX: 6.0,
                        radiusY: 6.0,
                    };
                    if let Ok(hb) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, alpha), None) {
                        rt.FillRoundedRectangle(&hr, &hb);
                    }
                    if model.hovered_zone == Some(zone) || model.pressed_zone == Some(zone) {
                        if let Ok(ob) =
                            rt.CreateSolidColorBrush(&rgba(255, 255, 255, alpha * 1.4), None)
                        {
                            rt.DrawRoundedRectangle(&hr, &ob, 0.75, None);
                        }
                    }
                }
            };

            // 0) Collapse toggle chevron (« / »)
            let (tog_l, tog_r) = layout.collapse_rect;
            draw_zone_hl(tog_l - 1.0, tog_r + 1.0, DockHitZone::CollapseToggle);
            let chevron: Vec<u16> = (if model.collapsed { "»" } else { "«" })
                .encode_utf16()
                .collect();
            let tog_col = if model.hovered_zone == Some(DockHitZone::CollapseToggle) {
                rgba(241, 245, 249, 0.98)
            } else {
                rgba(168, 178, 196, 0.82)
            };
            if let Ok(tb) = rt.CreateSolidColorBrush(&tog_col, None) {
                rt.DrawText(
                    &chevron,
                    &self.font_badge,
                    &D2D_RECT_F {
                        left: tog_l,
                        top: 0.0,
                        right: tog_r,
                        bottom: lh,
                    },
                    &tb,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            // Dividers
            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.11), None) {
                for &dx in &layout.dividers {
                    rt.DrawLine(
                        Vector2 { X: dx, Y: 8.0 },
                        Vector2 { X: dx, Y: lh - 8.0 },
                        &div,
                        1.0,
                        None,
                    );
                }
            }

            // Render every block in layout order
            for blk in &layout.blocks {
                match blk.id.as_str() {
                    "accounts" => {
                        for &(idx, rl, rr) in &layout.ring_rects {
                            if let Some(ring) = model.visible_rings.get(idx) {
                                draw_zone_hl(rl, rr, DockHitZone::Ring(idx));
                                self.draw_ring(rt, ring, rl, cy, model.hovered_zone == Some(DockHitZone::Ring(idx)));
                            }
                        }
                        if let Some((cl, cr)) = layout.overflow_rect {
                            let chip = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: cl,
                                    top: cy - 9.0,
                                    right: cr,
                                    bottom: cy + 9.0,
                                },
                                radiusX: 5.0,
                                radiusY: 5.0,
                            };
                            let bg_alpha = if model.pressed_zone == Some(DockHitZone::Overflow) {
                                0.24
                            } else if model.hovered_zone == Some(DockHitZone::Overflow) {
                                0.18
                            } else {
                                0.09
                            };
                            if let Ok(fill) =
                                rt.CreateSolidColorBrush(&rgba(255, 255, 255, bg_alpha), None)
                            {
                                rt.FillRoundedRectangle(&chip, &fill);
                            }
                            let lbl: Vec<u16> = if model.hidden_ring_count > 0 {
                                format!("+{}", model.hidden_ring_count).encode_utf16().collect()
                            } else {
                                "‹".encode_utf16().collect()
                            };
                            if let Ok(txt) =
                                rt.CreateSolidColorBrush(&rgba(232, 238, 248, 0.95), None)
                            {
                                rt.DrawText(
                                    &lbl,
                                    &self.font_badge,
                                    &chip.rect,
                                    &txt,
                                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                                    DWRITE_MEASURING_MODE_NATURAL,
                                );
                            }
                        }
                    }
                    "router" => {
                        draw_zone_hl(blk.left, blk.right, DockHitZone::Router);
                        let dot_col = match model.router_state.as_str() {
                            "running" => rgba(91, 212, 170, 1.0),
                            "queued" => rgba(96, 165, 250, 1.0),
                            "idle" => rgba(148, 163, 184, 0.72),
                            _ => rgba(248, 113, 113, 0.92),
                        };
                        if let Ok(b) = rt.CreateSolidColorBrush(&dot_col, None) {
                            rt.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: Vector2 {
                                        X: blk.left + 8.0,
                                        Y: cy,
                                    },
                                    radiusX: 4.2,
                                    radiusY: 4.2,
                                },
                                &b,
                            );
                        }
                        if !model.collapsed {
                            let q_str: Vec<u16> = if model.router_queued > 0 {
                                if model.router_queued > 99 {
                                    "99+".encode_utf16().collect()
                                } else {
                                    format!("{}", model.router_queued).encode_utf16().collect()
                                }
                            } else {
                                "R".encode_utf16().collect()
                            };
                            if let Ok(txt) =
                                rt.CreateSolidColorBrush(&rgba(235, 240, 248, 0.95), None)
                            {
                                rt.DrawText(
                                    &q_str,
                                    &self.font_badge,
                                    &D2D_RECT_F {
                                        left: blk.left + 14.0,
                                        top: cy - 9.0,
                                        right: blk.right,
                                        bottom: cy + 9.0,
                                    },
                                    &txt,
                                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                                    DWRITE_MEASURING_MODE_NATURAL,
                                );
                            }
                        }
                    }
                    "system" => {
                        draw_zone_hl(blk.left, blk.right, DockHitZone::System);
                        let mut bars = vec![
                            (model.cpu_pct.unwrap_or(0.0), rgba(96, 165, 250, 1.0)),
                            (model.mem_pct.unwrap_or(0.0), rgba(167, 150, 248, 1.0)),
                        ];
                        if let Some(d) = model.disk_pct {
                            bars.push((d, rgba(232, 185, 92, 1.0)));
                        }
                        bars.push((model.net_pct.unwrap_or(0.0), rgba(91, 212, 170, 1.0)));
                        let bar_h = lh - 14.0;
                        let bar_top = 7.0;
                        let mut bx = blk.left + 3.0;
                        for (pct, col) in bars {
                            let rail = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: bx,
                                    top: bar_top,
                                    right: bx + 4.5,
                                    bottom: bar_top + bar_h,
                                },
                                radiusX: 2.0,
                                radiusY: 2.0,
                            };
                            if let Ok(rb) =
                                rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.12), None)
                            {
                                rt.FillRoundedRectangle(&rail, &rb);
                            }
                            let fh = (bar_h * (pct as f32 / 100.0).clamp(0.08, 1.0)).max(2.0);
                            let fill = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: bx,
                                    top: bar_top + bar_h - fh,
                                    right: bx + 4.5,
                                    bottom: bar_top + bar_h,
                                },
                                radiusX: 2.0,
                                radiusY: 2.0,
                            };
                            if let Ok(fb) = rt.CreateSolidColorBrush(&col, None) {
                                rt.FillRoundedRectangle(&fill, &fb);
                            }
                            bx += 8.0;
                        }
                    }
                    "rate" => {
                        let rr = blk.right.min(lw - 4.0).max(blk.left + 44.0);
                        draw_zone_hl(blk.left, rr, DockHitZone::Rate);
                        let active = model.tok_per_sec.is_some_and(|v| v > 0.05);
                        let rate_txt: Vec<u16> = match model.tok_per_sec {
                            Some(v) if v >= 100.0 => format!("{:.0}", v).encode_utf16().collect(),
                            Some(v) if v > 0.0 => format!("{:.1}", v).encode_utf16().collect(),
                            Some(_) => "0.0".encode_utf16().collect(),
                            None => "—".encode_utf16().collect(),
                        };
                        let rate_col = if active {
                            rgba(124, 232, 192, 1.0)
                        } else {
                            rgba(162, 172, 190, 0.80)
                        };
                        if let Ok(rb) = rt.CreateSolidColorBrush(&rate_col, None) {
                            rt.DrawText(
                                &rate_txt,
                                &self.font_rate,
                                &D2D_RECT_F {
                                    left: blk.left,
                                    top: 3.0,
                                    right: rr,
                                    bottom: cy + 4.5,
                                },
                                &rb,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        }
                        let unit: Vec<u16> = "tok/s".encode_utf16().collect();
                        if let Ok(ub) = rt.CreateSolidColorBrush(&rgba(136, 148, 168, 0.9), None) {
                            rt.DrawText(
                                &unit,
                                &self.font_unit,
                                &D2D_RECT_F {
                                    left: blk.left,
                                    top: cy + 2.5,
                                    right: rr,
                                    bottom: lh - 2.0,
                                },
                                &ub,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        }
                    }
                    _ => {}
                }
            }

            let end_ok = rt.EndDraw(None, None).is_ok();
            if end_ok {
                let sz = SIZE {
                    cx: pw as i32,
                    cy: ph as i32,
                };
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
                    Some(self.surface.mem_dc),
                    Some(&src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
                self.layout = layout;
                self.last_frame_sig = sig;
            } else {
                self.rt = None;
                self.icons.clear();
                self.last_frame_sig = 0;
            }
            let _ = ReleaseDC(None, screen_dc);
            end_ok
        }
    }

    unsafe fn draw_ring(
        &self,
        rt: &ID2D1DCRenderTarget,
        ring: &DockRingItem,
        left: f32,
        cy: f32,
        hovered: bool,
    ) {
        unsafe {
        let cx = left + 17.0;
        let r_cy = cy + 3.5;
        let rad = 11.0;

        // Subtle warm outer halo if pace warns of early depletion
        if ring.pace_warning && !ring.has_error {
            if let Ok(halo) = rt.CreateSolidColorBrush(&rgba(232, 185, 92, 0.35), None) {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: r_cy },
                        radiusX: rad + 2.2,
                        radiusY: rad + 2.2,
                    },
                    &halo,
                    1.0,
                    None,
                );
            }
        }

        // Track
        let track_alpha = if hovered { 0.22 } else { 0.13 };
        if let Ok(track) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, track_alpha), None) {
            rt.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: r_cy },
                    radiusX: rad,
                    radiusY: rad,
                },
                &track,
                2.3,
                None,
            );
        }

        // Progress Arc + % label (or muted "—" when unknown)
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
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: cx, Y: r_cy },
                            radiusX: rad,
                            radiusY: rad,
                        },
                        &arc_brush,
                        2.5,
                        None,
                    );
                } else if frac > 0.01 {
                    draw_arc(&self.d2d, rt, cx, r_cy, rad, frac, &arc_brush, &self.stroke_round);
                }
            }
            let pct_str: Vec<u16> = format!("{:.0}%", rem).encode_utf16().collect();
            let pct_col = if hovered {
                rgba(248, 250, 252, 1.0)
            } else {
                rgba(226, 232, 240, 0.92)
            };
            if let Ok(txt) = rt.CreateSolidColorBrush(&pct_col, None) {
                rt.DrawText(
                    &pct_str,
                    &self.font_pct,
                    &D2D_RECT_F {
                        left: cx - 16.0,
                        top: 1.0,
                        right: cx + 16.0,
                        bottom: 11.5,
                    },
                    &txt,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        } else {
            let dash: Vec<u16> = "—".encode_utf16().collect();
            if let Ok(txt) = rt.CreateSolidColorBrush(&rgba(148, 163, 184, 0.72), None) {
                rt.DrawText(
                    &dash,
                    &self.font_pct,
                    &D2D_RECT_F {
                        left: cx - 14.0,
                        top: 1.0,
                        right: cx + 14.0,
                        bottom: 11.5,
                    },
                    &txt,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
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

        // Secondary window constraint indicator dot (bottom-right of ring) when secondary window is tight
        if let Some(sec) = ring.secondary_remaining_percent {
            if sec <= 30.0 {
                let dcol = if sec <= 10.0 {
                    rgba(248, 113, 113, 1.0)
                } else {
                    rgba(232, 185, 92, 1.0)
                };
                if let Ok(db) = rt.CreateSolidColorBrush(&dcol, None) {
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 {
                                X: cx + 9.0,
                                Y: r_cy + 9.0,
                            },
                            radiusX: 2.6,
                            radiusY: 2.6,
                        },
                        &db,
                    );
                }
            }
        }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// NATIVE D2D INSTANT SINGLE-ACCOUNT HOVER PREVIEW (< 4ms, ZERO WEBVIEW COST!)
// ═══════════════════════════════════════════════════════════════════════════

pub struct PreviewRenderer {
    d2d: ID2D1Factory,
    rt: Option<ID2D1DCRenderTarget>,
    surface: CachedSurface,
    icons: HashMap<&'static str, ID2D1Bitmap>,
    font_title: IDWriteTextFormat,
    font_sub: IDWriteTextFormat,
    font_row: IDWriteTextFormat,
    font_row_r: IDWriteTextFormat,
    font_small: IDWriteTextFormat,
    font_footer: IDWriteTextFormat,
}

impl PreviewRenderer {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mk = |size: f32, weight, align| -> windows::core::Result<IDWriteTextFormat> {
                let f = dwrite.CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("zh-CN"),
                )?;
                let _ = f.SetTextAlignment(align);
                let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                Ok(f)
            };
            Ok(Self {
                d2d,
                rt: None,
                surface: CachedSurface::default(),
                icons: HashMap::new(),
                font_title: mk(12.5, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                font_sub: mk(10.0, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                font_row: mk(11.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                font_row_r: mk(11.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                font_small: mk(9.5, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                font_footer: mk(9.5, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            })
        }
    }

    pub fn logical_size(ring: &DockRingItem) -> (i32, i32) {
        let win_count = ring.windows.len().min(4);
        let mut h: f32 = 58.0; // header + account hint
        if win_count == 0 {
            h += 28.0;
        } else {
            for w in ring.windows.iter().take(4) {
                h += 32.0;
                if w.pace.is_some() || w.previous_reset.is_some() {
                    h += 14.0;
                }
            }
        }
        if ring.reset_cards.as_ref().is_some_and(|rc| rc.available_count > 0) {
            h += 18.0;
        }
        if ring.error.is_some() {
            h += 18.0;
        }
        h += 26.0; // footer
        (286, (h.ceil() as i32).clamp(112, 310))
    }

    pub fn paint(&mut self, hwnd: HWND, dpi: u32, ring: &DockRingItem, palette: &str, zh: bool) {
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

        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return;
            }
            if !self.surface.ensure(screen_dc, pw, ph) {
                let _ = ReleaseDC(None, screen_dc);
                return;
            }
            let bind_rc = RECT {
                left: 0,
                top: 0,
                right: pw as i32,
                bottom: ph as i32,
            };

            let draw_ok = if let Some(rt) = self.rt.as_ref() {
                if rt.BindDC(self.surface.mem_dc, &bind_rc).is_ok() {
                    rt.SetDpi(dpi as f32, dpi as f32);
                    rt.BeginDraw();
                    rt.Clear(Some(&rgba(0, 0, 0, 0.0)));
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if !draw_ok {
                let _ = ReleaseDC(None, screen_dc);
                self.rt = None;
                self.icons.clear();
                return;
            }

            let rt = self.rt.as_ref().unwrap();
            let card = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 1.0,
                    top: 1.0,
                    right: lw - 1.0,
                    bottom: lh - 1.0,
                },
                radiusX: 11.0,
                radiusY: 11.0,
            };
            let (mut bg_col, border_col) = palette_colors(palette);
            bg_col.a = 0.96;
            if let Ok(bg) = rt.CreateSolidColorBrush(&bg_col, None) {
                rt.FillRoundedRectangle(&card, &bg);
            }
            if let Ok(bd) = rt.CreateSolidColorBrush(&border_col, None) {
                rt.DrawRoundedRectangle(&card, &bd, 1.0, None);
            }

            let accent_col = parse_hex_color(&ring.accent);
            let mut y = 11.0f32;

            // Header: Provider icon + Title + Plan badge
            let mut tx = 13.0f32;
            if let Some(bmp) = self.icons.get(ring.provider.as_str()) {
                rt.DrawBitmap(
                    bmp,
                    Some(&D2D_RECT_F {
                        left: tx,
                        top: y + 1.0,
                        right: tx + 16.0,
                        bottom: y + 17.0,
                    }),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
                tx += 22.0;
            }
            let title_str = match &ring.badge {
                Some(b) if !b.is_empty() => format!("{} · {}", ring.label, b),
                _ => ring.label.clone(),
            };
            draw_text(
                rt,
                &title_str,
                &self.font_title,
                D2D_RECT_F {
                    left: tx,
                    top: y,
                    right: lw - 12.0,
                    bottom: y + 18.0,
                },
                rgba(247, 248, 250, 1.0),
            );
            y += 19.0;

            let now = Utc::now();
            let base_sub = ring
                .account_hint
                .clone()
                .unwrap_or_else(|| ring.provider.clone());
            let sub_str = match ring.captured_at {
                Some(cap) => {
                    let mins = (now - cap).num_minutes().max(0);
                    let ago = if mins < 1 {
                        if zh { "刚刚".into() } else { "just now".into() }
                    } else if mins < 60 {
                        if zh { format!("{mins}m前") } else { format!("{mins}m ago") }
                    } else {
                        if zh { format!("{}h前", mins / 60) } else { format!("{}h ago", mins / 60) }
                    };
                    format!("{base_sub} · {ago}")
                }
                None => base_sub,
            };
            draw_text(
                rt,
                &sub_str,
                &self.font_sub,
                D2D_RECT_F {
                    left: 13.0,
                    top: y,
                    right: lw - 12.0,
                    bottom: y + 14.0,
                },
                rgba(148, 163, 184, 0.92),
            );
            y += 19.0;

            // Subtle divider
            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None) {
                rt.DrawLine(
                    Vector2 { X: 12.0, Y: y },
                    Vector2 { X: lw - 12.0, Y: y },
                    &div,
                    1.0,
                    None,
                );
            }
            y += 7.0;

            if ring.windows.is_empty() {
                let msg = if zh {
                    "暂无窗口额度数据"
                } else {
                    "No quota window data"
                };
                draw_text(
                    rt,
                    msg,
                    &self.font_sub,
                    D2D_RECT_F {
                        left: 13.0,
                        top: y,
                        right: lw - 13.0,
                        bottom: y + 20.0,
                    },
                    rgba(148, 163, 184, 0.85),
                );
                y += 24.0;
            } else {
                for w in ring.windows.iter().take(4) {
                    y = self.draw_preview_window(rt, w, lw, y, accent_col, now, zh);
                }
            }

            if let Some(rc) = &ring.reset_cards {
                if rc.available_count > 0 {
                    let txt = if zh {
                        format!("🎫 可用 {} 张重置卡", rc.available_count)
                    } else {
                        format!("🎫 {} reset card(s) available", rc.available_count)
                    };
                    draw_text(
                        rt,
                        &txt,
                        &self.font_small,
                        D2D_RECT_F {
                            left: 13.0,
                            top: y,
                            right: lw - 13.0,
                            bottom: y + 15.0,
                        },
                        rgba(91, 212, 170, 0.96),
                    );
                    y += 18.0;
                }
            }

            if let Some(err) = &ring.error {
                let txt = format!("⚠ {err}");
                draw_text(
                    rt,
                    &txt,
                    &self.font_small,
                    D2D_RECT_F {
                        left: 13.0,
                        top: y,
                        right: lw - 13.0,
                        bottom: y + 15.0,
                    },
                    rgba(248, 113, 113, 0.96),
                );
            }

            // Footer hint
            let footer = if zh {
                "点击查看全部额度与策略 · 移动鼠标切换账号"
            } else {
                "Click for full quota board · Hover other rings to switch"
            };
            draw_text(
                rt,
                footer,
                &self.font_footer,
                D2D_RECT_F {
                    left: 8.0,
                    top: lh - 22.0,
                    right: lw - 8.0,
                    bottom: lh - 6.0,
                },
                rgba(130, 142, 162, 0.82),
            );

            let end_ok = rt.EndDraw(None, None).is_ok();
            if end_ok {
                let sz = SIZE {
                    cx: pw as i32,
                    cy: ph as i32,
                };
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
                    Some(self.surface.mem_dc),
                    Some(&src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
            } else {
                self.rt = None;
                self.icons.clear();
            }
            let _ = ReleaseDC(None, screen_dc);
        }
    }

    unsafe fn draw_preview_window(
        &self,
        rt: &ID2D1DCRenderTarget,
        w: &QuotaWindow,
        lw: f32,
        mut y: f32,
        accent: D2D1_COLOR_F,
        now: DateTime<Utc>,
        zh: bool,
    ) -> f32 {
        unsafe {
        let rem = w.remaining_percent();
        let right_txt = match (w.unlimited, rem) {
            (true, _) => format!("∞ · {}", fmt_reset_short(w.resets_at, now, zh)),
            (false, Some(r)) => format!("{:.0}% · {}", r, fmt_reset_short(w.resets_at, now, zh)),
            (false, None) => "—".into(),
        };
        draw_text(
            rt,
            &w.label,
            &self.font_row,
            D2D_RECT_F {
                left: 13.0,
                top: y,
                right: lw * 0.55,
                bottom: y + 16.0,
            },
            rgba(226, 232, 240, 0.96),
        );
        draw_text(
            rt,
            &right_txt,
            &self.font_row_r,
            D2D_RECT_F {
                left: lw * 0.45,
                top: y,
                right: lw - 13.0,
                bottom: y + 16.0,
            },
            rgba(247, 248, 250, 0.98),
        );
        y += 18.0;

        // Progress track + fill
        let track_w = lw - 26.0;
        let track = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 13.0,
                top: y,
                right: 13.0 + track_w,
                bottom: y + 6.0,
            },
            radiusX: 3.0,
            radiusY: 3.0,
        };
        if let Ok(tb) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.10), None) {
            rt.FillRoundedRectangle(&track, &tb);
        }
        if let Some(r) = rem {
            let fill_w = (track_w * (r as f32 / 100.0).clamp(0.0, 1.0)).max(if r > 0.5 { 4.0 } else { 0.0 });
            if fill_w > 0.0 {
                let col = if r <= 10.0 {
                    rgba(248, 113, 113, 1.0)
                } else if r <= 30.0 {
                    rgba(232, 185, 92, 1.0)
                } else {
                    accent
                };
                let fill = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 13.0,
                        top: y,
                        right: 13.0 + fill_w,
                        bottom: y + 6.0,
                    },
                    radiusX: 3.0,
                    radiusY: 3.0,
                };
                if let Ok(fb) = rt.CreateSolidColorBrush(&col, None) {
                    rt.FillRoundedRectangle(&fill, &fb);
                }
            }
        }
        y += 11.0;

        // Pace + previous reset meta line
        if w.pace.is_some() || w.previous_reset.is_some() {
            let mut parts = Vec::new();
            let mut warn = false;
            if let Some(p) = &w.pace {
                warn = p.status != "safe";
                parts.push(if zh { p.label_zh.clone() } else { p.label_en.clone() });
            }
            if let Some(pr) = &w.previous_reset {
                parts.push(if zh {
                    format!("上轮余 {:.0}%", pr.remaining_percent)
                } else {
                    format!("Prev {:.0}%", pr.remaining_percent)
                });
            }
            let meta = parts.join(" · ");
            let col = if warn {
                rgba(232, 185, 92, 0.96)
            } else {
                rgba(148, 163, 184, 0.88)
            };
            draw_text(
                rt,
                &meta,
                &self.font_small,
                D2D_RECT_F {
                    left: 13.0,
                    top: y,
                    right: lw - 13.0,
                    bottom: y + 13.0,
                },
                col,
            );
            y += 15.0;
        } else {
            y += 3.0;
        }
        y
        }
    }
}

unsafe fn draw_text(
    rt: &ID2D1DCRenderTarget,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    color: D2D1_COLOR_F,
) {
    unsafe {
        let wide: Vec<u16> = text.encode_utf16().collect();
        if let Ok(b) = rt.CreateSolidColorBrush(&color, None) {
            rt.DrawText(
                &wide,
                fmt,
                &rect,
                &b,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

fn fmt_reset_short(resets_at: Option<DateTime<Utc>>, now: DateTime<Utc>, zh: bool) -> String {
    let Some(r) = resets_at else {
        return "—".into();
    };
    let mins = (r - now).num_minutes();
    if mins <= 0 {
        return if zh { "即将重置" } else { "Resetting" }.into();
    }
    if mins < 60 {
        format!("{mins}m")
    } else if mins < 48 * 60 {
        format!("{}h {}m", mins / 60, mins % 60)
    } else {
        format!("{}d {}h", mins / (24 * 60), (mins / 60) % 24)
    }
}

fn compute_dock_frame_sig(model: &DockRenderModel, pw: u32, ph: u32, dpi: u32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    pw.hash(&mut h);
    ph.hash(&mut h);
    dpi.hash(&mut h);
    model.collapsed.hash(&mut h);
    model.show_collapse_overflow.hash(&mut h);
    model.palette.hash(&mut h);
    model.block_order.hash(&mut h);
    model.hovered_zone.hash(&mut h);
    model.pressed_zone.hash(&mut h);
    model.hidden_ring_count.hash(&mut h);
    model.router_enabled.hash(&mut h);
    model.router_state.hash(&mut h);
    model.router_queued.hash(&mut h);
    model.show_system.hash(&mut h);
    model.cpu_pct.map(|v| v.round() as i32).hash(&mut h);
    model.mem_pct.map(|v| v.round() as i32).hash(&mut h);
    model.disk_pct.map(|v| v.round() as i32).hash(&mut h);
    model.net_pct.map(|v| v.round() as i32).hash(&mut h);
    model.tok_per_sec.map(|v| (v * 10.0).round() as i64).hash(&mut h);
    for r in &model.visible_rings {
        r.card_key.hash(&mut h);
        r.provider.hash(&mut h);
        r.accent.hash(&mut h);
        r.remaining_percent.map(|v| v.round() as i32).hash(&mut h);
        r.secondary_remaining_percent.map(|v| v.round() as i32).hash(&mut h);
        r.pace_warning.hash(&mut h);
        r.has_error.hash(&mut h);
    }
    h.finish()
}

fn draw_arc(
    factory: &ID2D1Factory,
    rt: &ID2D1DCRenderTarget,
    cx: f32,
    cy: f32,
    r: f32,
    frac: f32,
    brush: &ID2D1SolidColorBrush,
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
            arcSize: if frac > 0.5 {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        let _ = sink.Close();
        rt.DrawGeometry(&geo, brush, 2.5, stroke);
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
        "midnight" => (rgba(15, 20, 34, 0.92), rgba(147, 197, 253, 0.18)),
        "slate" => (rgba(28, 33, 44, 0.90), rgba(255, 255, 255, 0.16)),
        "obsidian" => (rgba(10, 11, 14, 0.94), rgba(255, 255, 255, 0.13)),
        "frost" => (rgba(36, 42, 54, 0.82), rgba(255, 255, 255, 0.24)),
        _ => (rgba(20, 23, 32, 0.90), rgba(255, 255, 255, 0.15)),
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
