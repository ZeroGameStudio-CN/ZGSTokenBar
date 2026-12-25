use std::collections::HashMap;
use std::f32::consts::PI;

use chrono::{DateTime, Local, Utc};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT,
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_GAMMA_2_2, D2D1_LINE_JOIN_ROUND, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget,
    ID2D1Factory, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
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
use zgs_core::ledger::UnifiedTokenSummary;
use zgs_core::providers::QuotaWindow;
use zgs_core::rate::LiveOutputRate;
use zgs_core::router::{RouterDurationSummary, RouterOverview, direct_view_active_request};
use zgs_core::sysmetrics::SystemMetricsSnapshot;

use crate::state::{DockRenderModel, DockRingItem};

const ICON_CODEX: &[u8] = include_bytes!("../../../assets/icons/openai-official-ios-icon.png");
const ICON_CLAUDE: &[u8] = include_bytes!("../../../assets/icons/claude-icon-rounded.png");
const ICON_AGY: &[u8] = include_bytes!("../../../assets/icons/antigravity-official-icon.png");
const ICON_GROK: &[u8] = include_bytes!("../../../assets/icons/grok-official-icon.png");
const ICON_CURSOR: &[u8] = include_bytes!("../../../assets/icons/cursor-official-icon.png");
const ICON_DEEPSEEK: &[u8] = include_bytes!("../../../assets/icons/deepseek-whale-icon.png");
const ICON_OPENCODE: &[u8] = include_bytes!("../../../assets/icons/opencode-official-icon.png");
const ICON_XAI: &[u8] = include_bytes!("../../../assets/icons/xai-official-icon.png");
const ICON_OPENROUTER: &[u8] = include_bytes!("../../../assets/icons/openrouter-official-icon.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DockHitZone {
    MoveHandle,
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
        !matches!(self, Self::Background | Self::MoveHandle)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockDropTarget {
    pub before_id: Option<String>,
    pub guide_x: f32,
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
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

#[derive(Debug, Clone, Default)]
pub struct DockLayout {
    pub logical_width: i32,
    pub move_handle_rect: Option<(f32, f32)>,
    pub collapse_rect: Option<(f32, f32)>,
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
        let blk_top = 3.0f32;
        let blk_bot = (lh - 3.0).max(blk_top + 8.0);

        // Subtle dedicated left grip for whole-bar dragging (separated from module block dragging).
        let grip_l = 3.0f32;
        let grip_r = 13.0f32;
        layout.move_handle_rect = Some((grip_l, grip_r));
        layout.hit_zones.push(HitRect {
            zone: DockHitZone::MoveHandle,
            left: 0.0,
            top: 0.0,
            right: grip_r + 1.0,
            bottom: lh,
        });

        let order: Vec<&str> = if model.block_order.is_empty() {
            vec!["accounts", "router", "system", "rate"]
        } else {
            model.block_order.iter().map(|s| s.as_str()).collect()
        };

        if model.collapsed {
            let mut x = grip_r + 2.0;
            let tog_l = x;
            let tog_r = tog_l + 18.0;
            layout.collapse_rect = Some((tog_l, tog_r));
            layout.hit_zones.push(HitRect {
                zone: DockHitZone::CollapseToggle,
                left: tog_l,
                top: blk_top,
                right: tog_r,
                bottom: blk_bot,
            });
            x = tog_r + 4.0;
            let mut drew_any = false;
            for block in order {
                let width = match block {
                    "router" if model.router_enabled => 22.0,
                    "rate" => 44.0,
                    _ => continue,
                };
                if drew_any {
                    layout.dividers.push(x + 3.0);
                    x += 6.0;
                }
                drew_any = true;
                let b_left = x;
                let b_right = x + width;
                let zone = if block == "router" {
                    DockHitZone::Router
                } else {
                    DockHitZone::Rate
                };
                layout.hit_zones.push(HitRect {
                    zone,
                    left: b_left,
                    top: blk_top,
                    right: b_right,
                    bottom: blk_bot,
                });
                layout.blocks.push(BlockLayout {
                    id: block.to_string(),
                    left: b_left,
                    top: blk_top,
                    right: b_right,
                    bottom: blk_bot,
                });
                x = b_right;
            }
            layout.logical_width = (x + 7.0).ceil().max(96.0) as i32;
            return layout;
        }

        // Expanded dock: clean left grip followed directly by reorderable module blocks.
        let mut x = grip_r + 3.0;
        let mut drew_any_block = false;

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
                layout.dividers.push(x + 4.0);
                x += 8.0;
            }
            drew_any_block = true;
            let b_left = x;

            match block {
                "accounts" => {
                    for idx in 0..model.visible_rings.len() {
                        let rl = x;
                        let rr = x + 32.0;
                        layout.ring_rects.push((idx, rl, rr));
                        layout.hit_zones.push(HitRect {
                            zone: DockHitZone::Ring(idx),
                            left: rl,
                            top: blk_top,
                            right: rr,
                            bottom: blk_bot,
                        });
                        x = rr;
                    }
                    if model.hidden_ring_count > 0 || model.show_collapse_overflow {
                        let cl = if model.visible_rings.is_empty() {
                            x
                        } else {
                            x + 2.0
                        };
                        let cr = cl + 22.0;
                        layout.overflow_rect = Some((cl, cr));
                        layout.hit_zones.push(HitRect {
                            zone: DockHitZone::Overflow,
                            left: cl,
                            top: blk_top,
                            right: cr,
                            bottom: blk_bot,
                        });
                        x = cr;
                    }
                }
                "router" => {
                    let rr = x + 28.0;
                    layout.hit_zones.push(HitRect {
                        zone: DockHitZone::Router,
                        left: b_left,
                        top: blk_top,
                        right: rr,
                        bottom: blk_bot,
                    });
                    x = rr;
                }
                "system" => {
                    // Classic 5 columns: C M D G N (8.4 DIP each + 2 DIP padding = 44 DIP)
                    let sr = x + 44.0;
                    layout.hit_zones.push(HitRect {
                        zone: DockHitZone::System,
                        left: b_left,
                        top: blk_top,
                        right: sr,
                        bottom: blk_bot,
                    });
                    x = sr;
                }
                "rate" => {
                    // Compact rate column matching legacy GlassDockPainter.DrawRate
                    let rr = x + 44.0;
                    layout.hit_zones.push(HitRect {
                        zone: DockHitZone::Rate,
                        left: b_left,
                        top: blk_top,
                        right: rr,
                        bottom: blk_bot,
                    });
                    x = rr;
                }
                _ => {}
            }
            layout.blocks.push(BlockLayout {
                id: block.to_string(),
                left: b_left,
                top: blk_top,
                right: x,
                bottom: blk_bot,
            });
        }

        layout.logical_width = (x + 8.0).ceil().max(108.0) as i32;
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

    pub fn block_at(&self, logical_x: f32, logical_y: f32) -> Option<&str> {
        for blk in &self.blocks {
            if blk.right > blk.left
                && logical_x >= blk.left
                && logical_x <= blk.right
                && logical_y >= blk.top
                && logical_y <= blk.bottom
            {
                return Some(blk.id.as_str());
            }
        }
        None
    }

    /// Resolve insertion drop target when dragging a dock module block horizontally across neighbors.
    /// Returns `None` if released outside the dock or back in the block's current slot.
    pub fn find_block_drop(
        &self,
        block_id: &str,
        logical_x: f32,
        logical_y: f32,
        logical_height: f32,
    ) -> Option<BlockDropTarget> {
        if logical_x < 0.0
            || logical_y < 0.0
            || logical_x >= self.logical_width as f32
            || logical_y >= logical_height
        {
            return None;
        }
        let mut found_source = false;
        let mut current_next_id: Option<&str> = None;
        let mut insertion: Option<BlockDropTarget> = None;
        let mut last_right = 0.0f32;
        let min_guide = self
            .move_handle_rect
            .map(|(_, r)| r + 2.0)
            .unwrap_or(4.0);

        for blk in &self.blocks {
            if blk.right <= blk.left {
                continue;
            }
            if blk.id == block_id {
                found_source = true;
                continue;
            }
            if found_source && current_next_id.is_none() {
                current_next_id = Some(blk.id.as_str());
            }
            let mid = (blk.left + blk.right) * 0.5;
            if insertion.is_none() && logical_x < mid {
                insertion = Some(BlockDropTarget {
                    before_id: Some(blk.id.clone()),
                    guide_x: (blk.left - 4.0).max(min_guide),
                });
            }
            last_right = blk.right;
        }

        if !found_source {
            return None;
        }
        let candidate = insertion.unwrap_or_else(|| BlockDropTarget {
            before_id: None,
            guide_x: (last_right + 4.0).min((self.logical_width as f32) - 4.0),
        });
        if candidate.before_id.as_deref() == current_next_id {
            return None;
        }
        Some(candidate)
    }

    #[allow(dead_code)]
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
    font_chip: IDWriteTextFormat,
    font_metric: IDWriteTextFormat,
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
                    lineJoin: D2D1_LINE_JOIN_ROUND,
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
            let font_rate = mk_font(11.5, DWRITE_FONT_WEIGHT_BOLD)?;
            let font_unit = mk_font(7.5, DWRITE_FONT_WEIGHT_REGULAR)?;
            let font_chip = mk_font(7.6, DWRITE_FONT_WEIGHT_BOLD)?;
            let font_metric = mk_font(7.0, DWRITE_FONT_WEIGHT_BOLD)?;
            let font_badge = mk_font(9.2, DWRITE_FONT_WEIGHT_BOLD)?;
            Ok(Self {
                d2d,
                _dwrite: dwrite,
                rt: None,
                surface: CachedSurface::default(),
                stroke_round,
                font_rate,
                font_unit,
                font_chip,
                font_metric,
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

    pub fn reset_render_target(&mut self) {
        self.rt = None;
        self.icons.clear();
        self.surface.release();
        self.last_frame_sig = 0;
    }

    pub fn paint(&mut self, hwnd: HWND, dpi: u32, model: &DockRenderModel) -> bool {
        if self.paint_once(hwnd, dpi, model) {
            return true;
        }
        // Recover immediately on first-frame D2DERR_RECREATE_TARGET after RDP/display switch
        if self.rt.is_none() {
            return self.paint_once(hwnd, dpi, model);
        }
        false
    }

    fn paint_once(&mut self, hwnd: HWND, dpi: u32, model: &DockRenderModel) -> bool {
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

            // Frosted vertical-gradient rounded glass pill honoring user backgroundPalette
            let pill = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 0.75,
                    top: 1.0,
                    right: lw - 0.75,
                    bottom: lh - 1.0,
                },
                radiusX: 10.0,
                radiusY: 10.0,
            };
            let (bg_top, bg_bot, border_col) = palette_gradient(&model.palette);
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: bg_top,
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: bg_bot,
                },
            ];
            if let Ok(sc) =
                rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: 0.0, Y: 1.0 },
                    endPoint: Vector2 { X: 0.0, Y: lh - 1.0 },
                };
                if let Ok(grad) = rt.CreateLinearGradientBrush(&props, None, &sc) {
                    rt.FillRoundedRectangle(&pill, &grad);
                }
            } else if let Ok(bg) = rt.CreateSolidColorBrush(&bg_bot, None) {
                rt.FillRoundedRectangle(&pill, &bg);
            }
            if let Ok(border) = rt.CreateSolidColorBrush(&border_col, None) {
                rt.DrawRoundedRectangle(&pill, &border, 1.0, None);
            }
            // Subtle top inner glass specular highlight
            if let Ok(sheen) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None) {
                rt.DrawLine(
                    Vector2 { X: 10.0, Y: 1.8 },
                    Vector2 { X: lw - 10.0, Y: 1.8 },
                    &sheen,
                    0.8,
                    None,
                );
            }

            let draw_zone_hl = |l: f32, r: f32, zone: DockHitZone| {
                let alpha = if model.pressed_zone == Some(zone) {
                    0.18
                } else if model.hovered_zone == Some(zone) {
                    0.09
                } else {
                    0.0
                };
                if alpha > 0.0 {
                    let hr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: l + 1.0,
                            top: 3.0,
                            right: (r - 1.0).max(l + 4.0),
                            bottom: lh - 3.0,
                        },
                        radiusX: 7.0,
                        radiusY: 7.0,
                    };
                    if let Ok(hb) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, alpha), None) {
                        rt.FillRoundedRectangle(&hr, &hb);
                    }
                    if let Ok(ob) =
                        rt.CreateSolidColorBrush(&rgba(255, 255, 255, alpha * 1.35), None)
                    {
                        rt.DrawRoundedRectangle(&hr, &ob, 0.75, None);
                    }
                }
            };

            // Subtle whole-bar drag grip (2x3 dots on left edge — separated from module reordering)
            if let Some((gl, gr)) = layout.move_handle_rect {
                let grip_active =
                    model.dragging_window || model.hovered_zone == Some(DockHitZone::MoveHandle);
                if grip_active {
                    let gpill = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: gl,
                            top: 5.0,
                            right: gr,
                            bottom: lh - 5.0,
                        },
                        radiusX: 5.0,
                        radiusY: 5.0,
                    };
                    let fill_a = if model.dragging_window { 0.16 } else { 0.08 };
                    if let Ok(gb) = rt.CreateSolidColorBrush(&rgba(148, 184, 255, fill_a), None) {
                        rt.FillRoundedRectangle(&gpill, &gb);
                    }
                }
                let dot_col = if model.dragging_window {
                    rgba(148, 184, 255, 0.92)
                } else if model.hovered_zone == Some(DockHitZone::MoveHandle) {
                    rgba(226, 232, 240, 0.68)
                } else {
                    rgba(203, 213, 225, 0.28)
                };
                if let Ok(db) = rt.CreateSolidColorBrush(&dot_col, None) {
                    let mx = (gl + gr) * 0.5;
                    for dx in [-1.8f32, 1.8f32] {
                        for dy in [-5.0f32, 0.0f32, 5.0f32] {
                            rt.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: Vector2 {
                                        X: mx + dx,
                                        Y: cy + dy,
                                    },
                                    radiusX: 1.0,
                                    radiusY: 1.0,
                                },
                                &db,
                            );
                        }
                    }
                }
                if let Ok(sep) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None) {
                    rt.DrawLine(
                        Vector2 { X: gr + 1.5, Y: 10.0 },
                        Vector2 {
                            X: gr + 1.5,
                            Y: lh - 10.0,
                        },
                        &sep,
                        0.75,
                        None,
                    );
                }
            }

            // Compact-only vector expand chevron (ONLY rendered when collapsed == true!)
            if let Some((tog_l, tog_r)) = layout.collapse_rect {
                let chip = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: tog_l,
                        top: cy - 8.5,
                        right: tog_r,
                        bottom: cy + 8.5,
                    },
                    radiusX: 8.5,
                    radiusY: 8.5,
                };
                let bg_alpha = if model.pressed_zone == Some(DockHitZone::CollapseToggle) {
                    0.26
                } else if model.hovered_zone == Some(DockHitZone::CollapseToggle) {
                    0.18
                } else {
                    0.10
                };
                if let Ok(fb) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, bg_alpha), None) {
                    rt.FillRoundedRectangle(&chip, &fb);
                }
                let mx = (tog_l + tog_r) / 2.0;
                draw_vector_chevron(
                    rt,
                    mx,
                    cy,
                    true,
                    rgba(241, 245, 249, 0.94),
                    &self.stroke_round,
                );
            }

            // Hairline block dividers
            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.12), None) {
                for &dx in &layout.dividers {
                    rt.DrawLine(
                        Vector2 { X: dx, Y: 8.5 },
                        Vector2 { X: dx, Y: lh - 8.5 },
                        &div,
                        0.9,
                        None,
                    );
                }
            }

            // Render every block in layout order
            for blk in &layout.blocks {
                // Visual highlight around the module currently being dragged to reorder
                if model.dragging_block_id.as_deref() == Some(blk.id.as_str()) {
                    let drect = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: blk.left,
                            top: blk.top,
                            right: blk.right,
                            bottom: blk.bottom,
                        },
                        radiusX: 7.5,
                        radiusY: 7.5,
                    };
                    if let Ok(fb) = rt.CreateSolidColorBrush(&rgba(122, 162, 247, 0.18), None) {
                        rt.FillRoundedRectangle(&drect, &fb);
                    }
                    if let Ok(eb) = rt.CreateSolidColorBrush(&rgba(148, 184, 255, 0.68), None) {
                        rt.DrawRoundedRectangle(&drect, &eb, 1.15, None);
                    }
                }
                match blk.id.as_str() {
                    "accounts" => {
                        for &(idx, rl, rr) in &layout.ring_rects {
                            if let Some(ring) = model.visible_rings.get(idx) {
                                let hovered = model.hovered_zone == Some(DockHitZone::Ring(idx));
                                let pressed = model.pressed_zone == Some(DockHitZone::Ring(idx));
                                self.draw_ring(rt, ring, rl, rr - rl, cy, hovered, pressed);
                            }
                        }
                        if let Some((cl, cr)) = layout.overflow_rect {
                            let chip_h = 17.0f32;
                            let chip = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: cl,
                                    top: cy - chip_h / 2.0,
                                    right: cr,
                                    bottom: cy + chip_h / 2.0,
                                },
                                radiusX: chip_h / 2.0,
                                radiusY: chip_h / 2.0,
                            };
                            let urgent_chip = model.hidden_ring_count > 0 && model.overflow_urgent;
                            let bg_alpha = if model.pressed_zone == Some(DockHitZone::Overflow) {
                                0.28
                            } else if model.hovered_zone == Some(DockHitZone::Overflow) {
                                0.21
                            } else {
                                0.12
                            };
                            let fill_col = if urgent_chip {
                                rgba(236, 107, 126, bg_alpha + 0.10)
                            } else {
                                rgba(255, 255, 255, bg_alpha)
                            };
                            let edge_col = if urgent_chip {
                                rgba(236, 107, 126, 0.65)
                            } else {
                                rgba(255, 255, 255, 0.18)
                            };
                            if let Ok(fill) = rt.CreateSolidColorBrush(&fill_col, None) {
                                rt.FillRoundedRectangle(&chip, &fill);
                            }
                            if let Ok(edge) = rt.CreateSolidColorBrush(&edge_col, None) {
                                rt.DrawRoundedRectangle(&chip, &edge, 0.8, None);
                            }
                            if model.hidden_ring_count > 0 {
                                let lbl: Vec<u16> = format!("+{}", model.hidden_ring_count)
                                    .encode_utf16()
                                    .collect();
                                let txt_col = if urgent_chip {
                                    rgba(255, 214, 220, 0.98)
                                } else {
                                    rgba(244, 247, 252, 0.96)
                                };
                                if let Ok(txt) = rt.CreateSolidColorBrush(&txt_col, None) {
                                    rt.DrawText(
                                        &lbl,
                                        &self.font_badge,
                                        &chip.rect,
                                        &txt,
                                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                                        DWRITE_MEASURING_MODE_NATURAL,
                                    );
                                }
                            } else {
                                // Crisp D2D vector chevron (<) instead of ugly font glyph
                                let mx = (cl + cr) / 2.0;
                                draw_vector_chevron(
                                    rt,
                                    mx,
                                    cy,
                                    false,
                                    rgba(236, 242, 250, 0.94),
                                    &self.stroke_round,
                                );
                            }
                        }
                    }
                    "router" => {
                        draw_zone_hl(blk.left, blk.right, DockHitZone::Router);
                        let icon_s = if model.collapsed { 15.0 } else { 19.0 };
                        let icon_l = blk.left + ((blk.right - blk.left) - icon_s) / 2.0;
                        let icon_t = cy - icon_s / 2.0;
                        self.draw_router_glyph(
                            rt,
                            icon_l,
                            icon_t,
                            icon_s,
                            &model.router_state,
                            model.router_attention,
                            bg_bot,
                        );
                        if !model.collapsed && model.router_queued > 0 {
                            let q_txt = if model.router_queued > 99 {
                                "99+".to_string()
                            } else {
                                format!("{}", model.router_queued)
                            };
                            self.draw_corner_chip(
                                rt,
                                (icon_l - 2.5).max(blk.left),
                                cy + 15.0,
                                &q_txt,
                                false,
                                model.hovered_zone == Some(DockHitZone::Router),
                            );
                        }
                    }
                    "system" => {
                        draw_zone_hl(blk.left, blk.right, DockHitZone::System);
                        let cols: [(&str, Option<f64>); 5] = [
                            ("C", model.cpu_pct),
                            ("M", model.mem_pct),
                            ("D", model.disk_pct),
                            ("G", model.gpu_pct),
                            ("N", model.net_pct),
                        ];
                        let pad = 1.0f32;
                        let col_w = ((blk.right - blk.left) - pad * 2.0) / 5.0;
                        let bar_w = 4.0f32;
                        let bar_top = 5.5f32;
                        let bar_h = 19.0f32;
                        let lbl_top = bar_top + bar_h + 1.0;
                        let lbl_bot = (lh - 3.5).max(lbl_top + 8.5);
                        let track_brush =
                            rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.16), None);
                        let lbl_brush =
                            rt.CreateSolidColorBrush(&rgba(176, 188, 206, 0.92), None);
                        let dim_lbl = rt.CreateSolidColorBrush(&rgba(148, 163, 184, 0.48), None);
                        for (i, (label, val)) in cols.iter().enumerate() {
                            let col_x = blk.left + pad + i as f32 * col_w;
                            let bar_x = col_x + (col_w - bar_w) / 2.0;
                            let rail = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: bar_x,
                                    top: bar_top,
                                    right: bar_x + bar_w,
                                    bottom: bar_top + bar_h,
                                },
                                radiusX: bar_w / 2.0,
                                radiusY: bar_w / 2.0,
                            };
                            if let Ok(rb) = &track_brush {
                                rt.FillRoundedRectangle(&rail, rb);
                            }
                            if let Some(v) = *val {
                                if v > 0.0 {
                                    let fh = (bar_h * (v as f32 / 100.0).clamp(0.0, 1.0)).max(bar_w);
                                    let fill = D2D1_ROUNDED_RECT {
                                        rect: D2D_RECT_F {
                                            left: bar_x,
                                            top: bar_top + bar_h - fh,
                                            right: bar_x + bar_w,
                                            bottom: bar_top + bar_h,
                                        },
                                        radiusX: bar_w / 2.0,
                                        radiusY: bar_w / 2.0,
                                    };
                                    if let Ok(fb) = rt.CreateSolidColorBrush(&load_color(v), None) {
                                        rt.FillRoundedRectangle(&fill, &fb);
                                    }
                                }
                            }
                            let wide: Vec<u16> = label.encode_utf16().collect();
                            let chosen = if val.is_some() { &lbl_brush } else { &dim_lbl };
                            if let Ok(b) = chosen {
                                rt.DrawText(
                                    &wide,
                                    &self.font_metric,
                                    &D2D_RECT_F {
                                        left: col_x - 1.0,
                                        top: lbl_top,
                                        right: col_x + col_w + 1.0,
                                        bottom: lbl_bot,
                                    },
                                    b,
                                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                                    DWRITE_MEASURING_MODE_NATURAL,
                                );
                            }
                        }
                    }
                    "rate" => {
                        let rr = blk.right.min(lw - 4.0).max(blk.left + 38.0);
                        draw_zone_hl(blk.left, rr, DockHitZone::Rate);
                        let active = model.tok_per_sec.is_some_and(|v| v > 0.05);
                        let rate_txt: Vec<u16> = match model.tok_per_sec {
                            Some(v) if v >= 100.0 => format!("{:.0}", v).encode_utf16().collect(),
                            Some(v) if v > 0.0 => format!("{:.1}", v).encode_utf16().collect(),
                            Some(_) => "0.0".encode_utf16().collect(),
                            None => "—".encode_utf16().collect(),
                        };
                        let num_rect = D2D_RECT_F {
                            left: blk.left,
                            top: 4.5,
                            right: rr,
                            bottom: cy + 3.5,
                        };
                        // Subtle frosted sapphire-platinum capsule behind active readout
                        if active {
                            let glow = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: blk.left + 2.5,
                                    top: 6.5,
                                    right: rr - 2.5,
                                    bottom: cy + 2.0,
                                },
                                radiusX: 7.0,
                                radiusY: 7.0,
                            };
                            if let Ok(gb) =
                                rt.CreateSolidColorBrush(&rgba(122, 162, 247, 0.14), None)
                            {
                                rt.FillRoundedRectangle(&glow, &gb);
                            }
                            if let Ok(ge) =
                                rt.CreateSolidColorBrush(&rgba(148, 184, 255, 0.22), None)
                            {
                                rt.DrawRoundedRectangle(&glow, &ge, 0.7, None);
                            }
                        }
                        let rate_col = if active {
                            rgba(248, 250, 252, 1.0)
                        } else {
                            rgba(162, 174, 194, 0.76)
                        };
                        if let Ok(rb) = rt.CreateSolidColorBrush(&rate_col, None) {
                            rt.DrawText(
                                &rate_txt,
                                &self.font_rate,
                                &num_rect,
                                &rb,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        }
                        // Crisp luminous sapphire live dot beside "tok/s"
                        let unit_top = cy + 2.0;
                        let unit_bot = lh - 4.0;
                        let unit_cy = (unit_top + unit_bot) / 2.0;
                        if active {
                            let dot_x = (blk.left + rr) / 2.0 - 15.5;
                            if dot_x >= blk.left + 2.5 {
                                if let Ok(db) =
                                    rt.CreateSolidColorBrush(&rgba(122, 162, 247, 0.96), None)
                                {
                                    rt.FillEllipse(
                                        &D2D1_ELLIPSE {
                                            point: Vector2 {
                                                X: dot_x,
                                                Y: unit_cy + 0.3,
                                            },
                                            radiusX: 1.5,
                                            radiusY: 1.5,
                                        },
                                        &db,
                                    );
                                }
                            }
                        }
                        let unit: Vec<u16> = "tok/s".encode_utf16().collect();
                        if let Ok(ub) = rt.CreateSolidColorBrush(&rgba(148, 163, 184, 0.88), None) {
                            rt.DrawText(
                                &unit,
                                &self.font_unit,
                                &D2D_RECT_F {
                                    left: blk.left + if active { 4.0 } else { 0.0 },
                                    top: unit_top,
                                    right: rr,
                                    bottom: unit_bot,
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

            // Crisp emerald vertical drop insertion guide when reordering a dock module block
            if let Some(gx) = model.block_drop_guide_x {
                let top_y = 5.5f32;
                let bot_y = lh - 5.5;
                if let Ok(glow) = rt.CreateSolidColorBrush(&rgba(74, 222, 128, 0.28), None) {
                    rt.DrawLine(
                        Vector2 { X: gx, Y: top_y },
                        Vector2 { X: gx, Y: bot_y },
                        &glow,
                        5.0,
                        &self.stroke_round,
                    );
                }
                if let Ok(core) = rt.CreateSolidColorBrush(&rgba(74, 222, 128, 0.96), None) {
                    rt.DrawLine(
                        Vector2 { X: gx, Y: top_y },
                        Vector2 { X: gx, Y: bot_y },
                        &core,
                        2.0,
                        &self.stroke_round,
                    );
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: gx, Y: top_y },
                            radiusX: 2.1,
                            radiusY: 2.1,
                        },
                        &core,
                    );
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: gx, Y: bot_y },
                            radiusX: 2.1,
                            radiusY: 2.1,
                        },
                        &core,
                    );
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

    /// Dual concentric quota ring (outer = primary window, inner = secondary window)
    /// with semantic health-band colors (Emerald >30%, Gold 15-30%, Coral <=15%),
    /// circular provider watermark inside, hover accent halo, and sleek corner % pill chip.
    unsafe fn draw_ring(
        &self,
        rt: &ID2D1DCRenderTarget,
        ring: &DockRingItem,
        left: f32,
        slot_w: f32,
        cy: f32,
        hovered: bool,
        pressed: bool,
    ) {
        unsafe {
            let cx = left + slot_w / 2.0;
            let r_cy = cy - 0.5;
            let outer_rad = 11.7f32;
            let outer_stroke = 2.7f32;

            // Soft radial hover / press halo around ring (legacy GlassDockPainter.DrawItem)
            if hovered || pressed {
                let mut halo_col = parse_hex_color(&ring.accent);
                halo_col.a = if pressed { 0.42 } else { 0.28 };
                if let Ok(hb) = rt.CreateSolidColorBrush(&halo_col, None) {
                    rt.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: cx, Y: r_cy },
                            radiusX: outer_rad + 2.4,
                            radiusY: outer_rad + 2.4,
                        },
                        &hb,
                        2.0,
                        None,
                    );
                }
                let wash_alpha = if pressed { 0.16 } else { 0.09 };
                if let Ok(wb) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, wash_alpha), None) {
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: cx, Y: r_cy },
                            radiusX: outer_rad + 1.5,
                            radiusY: outer_rad + 1.5,
                        },
                        &wb,
                    );
                }
            }

            // Subtle champagne pace-warning halo when primary window depletes before reset
            if ring.pace_warning && !ring.has_error && !hovered {
                if let Ok(halo) = rt.CreateSolidColorBrush(&rgba(230, 181, 102, 0.34), None) {
                    rt.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: cx, Y: r_cy },
                            radiusX: outer_rad + 2.3,
                            radiusY: outer_rad + 2.3,
                        },
                        &halo,
                        1.0,
                        None,
                    );
                }
            }

            // Outer ring track
            let track_alpha = if hovered { 0.24 } else { 0.17 };
            if let Ok(track) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, track_alpha), None) {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: r_cy },
                        radiusX: outer_rad,
                        radiusY: outer_rad,
                    },
                    &track,
                    outer_stroke,
                    None,
                );
            }

            // Outer ring progress arc (luxury provider accent when healthy, Champagne <=30%, Soft Rose <=15%)
            if let Some(rem) = ring.remaining_percent {
                let frac = (rem / 100.0).clamp(0.0, 1.0) as f32;
                let col = ring_color(&ring.provider, Some(rem), false);
                if let Ok(arc_brush) = rt.CreateSolidColorBrush(&col, None) {
                    if frac >= 0.995 {
                        rt.DrawEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2 { X: cx, Y: r_cy },
                                radiusX: outer_rad,
                                radiusY: outer_rad,
                            },
                            &arc_brush,
                            outer_stroke,
                            None,
                        );
                    } else if frac > 0.005 {
                        draw_arc(
                            &self.d2d,
                            rt,
                            cx,
                            r_cy,
                            outer_rad,
                            frac,
                            outer_stroke,
                            &arc_brush,
                            &self.stroke_round,
                        );
                    }
                }
            } else if ring.balance_text.is_some() {
                // Balance-only provider ring (DeepSeek / xAI / OpenRouter): crisp full provider accent halo
                let col = ring_color(&ring.provider, Some(100.0), false);
                if let Ok(arc_brush) = rt.CreateSolidColorBrush(&col, None) {
                    rt.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: cx, Y: r_cy },
                            radiusX: outer_rad,
                            radiusY: outer_rad,
                        },
                        &arc_brush,
                        outer_stroke,
                        None,
                    );
                }
            }

            // Inner concentric ring (secondary quota window — e.g. 5h inside 7d; red if weekly-blocked!)
            let has_inner = ring.secondary_remaining_percent.is_some() || ring.weekly_blocked;
            if let Some(sec) = ring.secondary_remaining_percent {
                let inner_stroke = 1.5f32;
                let inner_rad = outer_rad - (outer_stroke * 0.5 + inner_stroke * 0.5 + 1.35);
                if inner_rad > 3.5 {
                    if let Ok(itrk) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.13), None) {
                        rt.DrawEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2 { X: cx, Y: r_cy },
                                radiusX: inner_rad,
                                radiusY: inner_rad,
                            },
                            &itrk,
                            inner_stroke,
                            None,
                        );
                    }
                    let s_frac = (sec / 100.0).clamp(0.0, 1.0) as f32;
                    let mut scol = if ring.weekly_blocked {
                        rgba(236, 107, 126, 0.96)
                    } else {
                        ring_color(&ring.provider, Some(sec), true)
                    };
                    scol.a = 0.92;
                    if let Ok(ib) = rt.CreateSolidColorBrush(&scol, None) {
                        if s_frac >= 0.995 {
                            rt.DrawEllipse(
                                &D2D1_ELLIPSE {
                                    point: Vector2 { X: cx, Y: r_cy },
                                    radiusX: inner_rad,
                                    radiusY: inner_rad,
                                },
                                &ib,
                                inner_stroke,
                                None,
                            );
                        } else if s_frac > 0.005 {
                            draw_arc(
                                &self.d2d,
                                rt,
                                cx,
                                r_cy,
                                inner_rad,
                                s_frac,
                                inner_stroke,
                                &ib,
                                &self.stroke_round,
                            );
                        }
                    }
                }
            }

            // Expected-remaining pace tick mark on the outer ring (100% - elapsed share)
            if let Some(exp) = ring.expected_remaining_percent {
                if ring.remaining_percent.is_some_and(|r| r > 0.0) {
                    let frac = (exp / 100.0).clamp(0.0, 1.0) as f32;
                    let ang = -PI / 2.0 + frac * 2.0 * PI;
                    let inner_r = outer_rad - 2.3;
                    let outer_r = outer_rad + 2.1;
                    let p0 = Vector2 {
                        X: cx + inner_r * ang.cos(),
                        Y: r_cy + inner_r * ang.sin(),
                    };
                    let p1 = Vector2 {
                        X: cx + outer_r * ang.cos(),
                        Y: r_cy + outer_r * ang.sin(),
                    };
                    if let Ok(tb) = rt.CreateSolidColorBrush(&rgba(248, 250, 252, 0.86), None) {
                        rt.DrawLine(p0, p1, &tb, 1.35, &self.stroke_round);
                    }
                }
            }

            // Official provider icon centered inside ring (sized cleanly for inner ring)
            if let Some(bmp) = self.icons.get(ring.provider.as_str()) {
                let s = if has_inner { 10.6 } else { 12.6 };
                rt.DrawBitmap(
                    bmp,
                    Some(&D2D_RECT_F {
                        left: cx - s / 2.0,
                        top: r_cy - s / 2.0,
                        right: cx + s / 2.0,
                        bottom: r_cy + s / 2.0,
                    }),
                    0.96,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }

            // Sleek bottom-left corner % (or compact balance) pill chip
            let (chip_txt, critical) = match ring.remaining_percent {
                Some(rem) => (format!("{:.0}%", rem), rem <= 15.0 || ring.weekly_blocked),
                None => match ring.balance_text.as_deref() {
                    Some(bal) => (compact_balance_chip(bal), false),
                    None => ("—".to_string(), false),
                },
            };
            self.draw_corner_chip(rt, left + 0.5, cy + 16.0, &chip_txt, critical, hovered);

            // Compact top-right multi-account index badge (1, 2, ...) when sibling accounts share a provider
            if let Some(idx_num) = ring.account_index.filter(|&n| n > 0) {
                let idx_txt = idx_num.to_string();
                let w = ((idx_txt.chars().count().max(1) as f32) * 4.8 + 5.5).clamp(11.5, 27.0);
                self.draw_corner_chip(
                    rt,
                    left + slot_w - w - 0.5,
                    r_cy - outer_rad + 7.5,
                    &idx_txt,
                    false,
                    hovered,
                );
            }
        }
    }

    /// Unified dock small-number pill chip (used for ring %, account index, and Router queue count).
    unsafe fn draw_corner_chip(
        &self,
        rt: &ID2D1DCRenderTarget,
        left: f32,
        bottom: f32,
        text: &str,
        critical: bool,
        hovered: bool,
    ) {
        unsafe {
            let char_count = text.chars().count().max(1) as f32;
            let width = (char_count * 4.8 + 5.5).clamp(11.5, 27.0);
            let height = 11.2f32;
            let pill = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left,
                    top: bottom - height,
                    right: left + width,
                    bottom,
                },
                radiusX: height / 2.0,
                radiusY: height / 2.0,
            };
            if let Ok(bg) = rt.CreateSolidColorBrush(&rgba(10, 12, 18, 0.82), None) {
                rt.FillRoundedRectangle(&pill, &bg);
            }
            let edge_col = if critical {
                rgba(236, 107, 126, 0.78)
            } else {
                rgba(255, 255, 255, if hovered { 0.42 } else { 0.24 })
            };
            if let Ok(eb) = rt.CreateSolidColorBrush(&edge_col, None) {
                rt.DrawRoundedRectangle(&pill, &eb, 0.75, None);
            }
            let txt_col = if critical {
                rgba(244, 132, 148, 1.0)
            } else {
                rgba(244, 247, 252, 0.96)
            };
            let wide: Vec<u16> = text.encode_utf16().collect();
            if let Ok(tb) = rt.CreateSolidColorBrush(&txt_col, None) {
                rt.DrawText(
                    &wide,
                    &self.font_chip,
                    &D2D_RECT_F {
                        left: pill.rect.left,
                        top: pill.rect.top - 0.5,
                        right: pill.rect.right,
                        bottom: pill.rect.bottom + 0.5,
                    },
                    &tb,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
    }

    /// Authentic 1-to-3 branching vector Router glyph (direct D2D port of legacy RouterCardRenderer).
    unsafe fn draw_router_glyph(
        &self,
        rt: &ID2D1DCRenderTarget,
        left: f32,
        top: f32,
        s: f32,
        state: &str,
        attention: bool,
        surface_bg: D2D1_COLOR_F,
    ) {
        unsafe {
            let dim = matches!(state, "offline" | "unknown");
            let stroke_col = if dim {
                rgba(100, 116, 139, 0.85)
            } else {
                rgba(203, 213, 225, 0.90)
            };
            let state_col = match state {
                "running" => rgba(76, 195, 168, 1.0),
                "queued" | "waiting" => rgba(122, 162, 247, 1.0),
                "cleanup" => rgba(230, 181, 102, 1.0),
                "idle" => rgba(148, 163, 184, 0.92),
                _ => rgba(236, 107, 126, 0.96),
            };
            let active_idx: i32 = match state {
                "running" => 1,
                "cleanup" => 2,
                "queued" | "waiting" => 0,
                _ => -1,
            };

            let root = Vector2 {
                X: left + s * 0.20,
                Y: top + s * 0.50,
            };
            let fork = Vector2 {
                X: left + s * 0.44,
                Y: root.Y,
            };
            let out_x = left + s * 0.84;
            let outs = [
                Vector2 {
                    X: out_x,
                    Y: top + s * 0.18,
                },
                Vector2 {
                    X: out_x,
                    Y: top + s * 0.50,
                },
                Vector2 {
                    X: out_x,
                    Y: top + s * 0.82,
                },
            ];

            let stroke_w = (s / 12.5).max(1.3);
            let Ok(base_brush) = rt.CreateSolidColorBrush(&stroke_col, None) else {
                return;
            };
            let Ok(active_brush) = rt.CreateSolidColorBrush(&state_col, None) else {
                return;
            };

            for (i, &target) in outs.iter().enumerate() {
                let is_active = i as i32 == active_idx;
                let brush = if is_active { &active_brush } else { &base_brush };
                let w = if is_active { stroke_w + 0.25 } else { stroke_w };
                if let Ok(geo) = self.d2d.CreatePathGeometry() {
                    if let Ok(sink) = geo.Open() {
                        sink.BeginFigure(root, D2D1_FIGURE_BEGIN_HOLLOW);
                        sink.AddLine(fork);
                        if i == 1 {
                            sink.AddLine(target);
                        } else {
                            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                                point1: Vector2 {
                                    X: fork.X + s * 0.16,
                                    Y: fork.Y,
                                },
                                point2: Vector2 {
                                    X: target.X - s * 0.20,
                                    Y: target.Y,
                                },
                                point3: Vector2 {
                                    X: target.X - s * 0.04,
                                    Y: target.Y,
                                },
                            });
                        }
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        let _ = sink.Close();
                        rt.DrawGeometry(&geo, brush, w, &self.stroke_round);
                    }
                }
            }

            // Three output nodes
            let out_r = (s * 0.09).max(1.4);
            for (i, &target) in outs.iter().enumerate() {
                let brush = if i as i32 == active_idx {
                    &active_brush
                } else {
                    &base_brush
                };
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: target,
                        radiusX: out_r,
                        radiusY: out_r,
                    },
                    brush,
                );
            }

            // Root node with subtle surface knockout ring
            let root_r = (s * 0.125).max(1.8);
            if let Ok(ko) = rt.CreateSolidColorBrush(&surface_bg, None) {
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: root,
                        radiusX: root_r + 1.0,
                        radiusY: root_r + 1.0,
                    },
                    &ko,
                );
            }
            if state == "unknown" {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: root,
                        radiusX: root_r,
                        radiusY: root_r,
                    },
                    &base_brush,
                    stroke_w,
                    None,
                );
            } else {
                let root_brush = if dim { &base_brush } else { &active_brush };
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: root,
                        radiusX: root_r,
                        radiusY: root_r,
                    },
                    root_brush,
                );
            }

            // Upper-right red alert dot when any slot is dirty_blocked / offline / primary alert!
            if attention {
                let alert_pt = Vector2 {
                    X: left + s * 0.90,
                    Y: top + s * 0.10,
                };
                if let Ok(ko) = rt.CreateSolidColorBrush(&surface_bg, None) {
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: alert_pt,
                            radiusX: 3.4,
                            radiusY: 3.4,
                        },
                        &ko,
                    );
                }
                if let Ok(ab) = rt.CreateSolidColorBrush(&rgba(236, 107, 126, 1.0), None) {
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: alert_pt,
                            radiusX: 2.3,
                            radiusY: 2.3,
                        },
                        &ab,
                    );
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
    last_sig: u64,
}

impl PreviewRenderer {
    pub fn invalidate(&mut self) {
        self.last_sig = 0;
    }

    pub fn release_surface(&mut self) {
        self.surface.release();
        self.last_sig = 0;
    }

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
                let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                if let Ok(ellipsis) = dwrite.CreateEllipsisTrimmingSign(&f) {
                    let trim = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    let _ = f.SetTrimming(&trim, Some(&ellipsis));
                }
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
                last_sig: 0,
            })
        }
    }

    pub const UNIFIED_LOGICAL_WIDTH: i32 = 328;
    pub const UNIFIED_LOGICAL_HEIGHT: i32 = 286;

    pub fn unified_logical_size() -> (i32, i32) {
        (Self::UNIFIED_LOGICAL_WIDTH, Self::UNIFIED_LOGICAL_HEIGHT)
    }

    #[allow(dead_code)]
    pub fn logical_size(_ring: &DockRingItem) -> (i32, i32) {
        Self::unified_logical_size()
    }

    #[allow(dead_code)]
    pub fn logical_size_system() -> (i32, i32) {
        Self::unified_logical_size()
    }

    #[allow(dead_code)]
    pub fn logical_size_rate(_rate: &LiveOutputRate) -> (i32, i32) {
        Self::unified_logical_size()
    }

    /// Dedicated instant (<4ms) Native D2D Live Throughput (`tok/s`) Hover Card —
    /// zero WebView2 launch latency, 60s sparkline, per-provider breakdown, and token totals!
    pub fn paint_rate(
        &mut self,
        hwnd: HWND,
        dpi: u32,
        rate: &LiveOutputRate,
        tokens: &UnifiedTokenSummary,
        palette: &str,
        zh: bool,
    ) {
        let mut rc = RECT::default();
        unsafe {
            if GetClientRect(hwnd, &mut rc).is_err() {
                return;
            }
        }
        let pw = (rc.right - rc.left).max(1) as u32;
        let ph = (rc.bottom - rc.top).max(1) as u32;
        let sig = compute_rate_preview_sig(rate, tokens, pw, ph, dpi, palette, zh);
        if sig == self.last_sig && sig != 0 {
            return;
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
            let (mut bg_top, mut bg_bot, border_col) = palette_gradient(palette);
            bg_top.a = 0.97;
            bg_bot.a = 0.98;
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: bg_top },
                D2D1_GRADIENT_STOP { position: 1.0, color: bg_bot },
            ];
            if let Ok(sc) =
                rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: 0.0, Y: 1.0 },
                    endPoint: Vector2 { X: 0.0, Y: lh - 1.0 },
                };
                if let Ok(grad) = rt.CreateLinearGradientBrush(&props, None, &sc) {
                    rt.FillRoundedRectangle(&card, &grad);
                }
            }
            if let Ok(bd) = rt.CreateSolidColorBrush(&border_col, None) {
                rt.DrawRoundedRectangle(&card, &bd, 1.0, None);
            }

            let active = rate.total_tok_s.is_some_and(|v| v > 0.05);
            let mut y = 11.0f32;
            let dot_col = if active {
                rgba(122, 162, 247, 1.0)
            } else {
                rgba(148, 163, 184, 0.72)
            };
            if let Ok(db) = rt.CreateSolidColorBrush(&dot_col, None) {
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: 18.0, Y: y + 8.5 },
                        radiusX: 3.4,
                        radiusY: 3.4,
                    },
                    &db,
                );
            }
            let title = if zh { "实时吞吐 · 30s 滑窗" } else { "Live Throughput · 30s" };
            draw_text(
                rt,
                title,
                &self.font_title,
                D2D_RECT_F {
                    left: 26.0,
                    top: y,
                    right: lw - 108.0,
                    bottom: y + 17.0,
                },
                rgba(241, 245, 249, 0.98),
            );
            let speed_txt = match rate.total_tok_s {
                Some(v) if v >= 100.0 => format!("{v:.0} tok/s"),
                Some(v) if v > 0.0 => format!("{v:.1} tok/s"),
                _ => "0.0 tok/s".into(),
            };
            draw_text(
                rt,
                &speed_txt,
                &self.font_row_r,
                D2D_RECT_F {
                    left: lw - 108.0,
                    top: y,
                    right: lw - 13.0,
                    bottom: y + 17.0,
                },
                if active {
                    rgba(148, 184, 255, 1.0)
                } else {
                    rgba(148, 163, 184, 0.85)
                },
            );
            y += 18.0;
            let sub = if zh {
                format!(
                    "生成中 {} · 工具中 {} · 活跃会话 {}",
                    rate.generating_count, rate.tools_count, rate.active_session_count
                )
            } else {
                format!(
                    "Gen {} · Tools {} · Active {}",
                    rate.generating_count, rate.tools_count, rate.active_session_count
                )
            };
            draw_text(
                rt,
                &sub,
                &self.font_small,
                D2D_RECT_F {
                    left: 13.0,
                    top: y,
                    right: lw - 13.0,
                    bottom: y + 13.0,
                },
                rgba(148, 163, 184, 0.88),
            );
            y += 17.0;

            // 60-second real-time sparkline chart
            let chart_l = 13.0f32;
            let chart_r = lw - 13.0;
            let chart_t = y;
            let chart_h = 62.0f32;
            let chart_b = chart_t + chart_h;
            let chart_box = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: chart_l,
                    top: chart_t,
                    right: chart_r,
                    bottom: chart_b,
                },
                radiusX: 6.0,
                radiusY: 6.0,
            };
            if let Ok(cb) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.04), None) {
                rt.FillRoundedRectangle(&chart_box, &cb);
            }
            if let Ok(ce) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None) {
                rt.DrawRoundedRectangle(&chart_box, &ce, 0.75, None);
            }
            let pts = &rate.sparkline_60s;
            let max_v = pts
                .iter()
                .copied()
                .fold(0.0f64, f64::max)
                .max(rate.total_tok_s.unwrap_or(0.0))
                .max(10.0);
            if pts.len() >= 2 {
                let inner_l = chart_l + 4.0;
                let inner_r = chart_r - 4.0;
                let inner_t = chart_t + 12.0;
                let inner_b = chart_b - 4.0;
                let step = (inner_r - inner_l) / (pts.len() - 1) as f32;
                let to_pt = |i: usize, v: f64| Vector2 {
                    X: inner_l + i as f32 * step,
                    Y: inner_b - ((v / max_v).clamp(0.0, 1.0) as f32) * (inner_b - inner_t),
                };
                // Filled area beneath curve
                if let Ok(geo) = self.d2d.CreatePathGeometry() {
                    if let Ok(sink) = geo.Open() {
                        sink.BeginFigure(
                            Vector2 { X: inner_l, Y: inner_b },
                            D2D1_FIGURE_BEGIN_FILLED,
                        );
                        for (i, &v) in pts.iter().enumerate() {
                            sink.AddLine(to_pt(i, v));
                        }
                        sink.AddLine(Vector2 { X: inner_r, Y: inner_b });
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        let _ = sink.Close();
                        if let Ok(fb) = rt.CreateSolidColorBrush(&rgba(122, 162, 247, 0.18), None) {
                            rt.FillGeometry(&geo, &fb, None);
                        }
                    }
                }
                // Crisp top stroke
                if let Ok(geo) = self.d2d.CreatePathGeometry() {
                    if let Ok(sink) = geo.Open() {
                        sink.BeginFigure(to_pt(0, pts[0]), D2D1_FIGURE_BEGIN_HOLLOW);
                        for (i, &v) in pts.iter().enumerate().skip(1) {
                            sink.AddLine(to_pt(i, v));
                        }
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        let _ = sink.Close();
                        if let Ok(lb) = rt.CreateSolidColorBrush(&rgba(148, 184, 255, 0.96), None) {
                            rt.DrawGeometry(&geo, &lb, 1.5, None);
                        }
                    }
                }
            }
            let peak_lbl = if zh {
                format!("60s 峰值 {:.0} tok/s", max_v)
            } else {
                format!("60s peak {:.0} tok/s", max_v)
            };
            draw_text(
                rt,
                &peak_lbl,
                &self.font_small,
                D2D_RECT_F {
                    left: chart_l + 6.0,
                    top: chart_t + 2.0,
                    right: chart_r - 6.0,
                    bottom: chart_t + 13.0,
                },
                rgba(148, 163, 184, 0.78),
            );
            y = chart_b + 8.0;

            // Per-provider sliding-window throughput share rows
            if !rate.providers.is_empty() {
                draw_text(
                    rt,
                    if zh { "各平台实时速率贡献" } else { "Per-Provider Breakdown" },
                    &self.font_small,
                    D2D_RECT_F {
                        left: 13.0,
                        top: y,
                        right: lw - 13.0,
                        bottom: y + 13.0,
                    },
                    rgba(148, 163, 184, 0.85),
                );
                y += 15.0;
                for p in rate.providers.iter().take(4) {
                    let pcol = ring_color(&p.provider_id, Some(80.0), false);
                    if let Ok(pb) = rt.CreateSolidColorBrush(&pcol, None) {
                        rt.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2 { X: 17.0, Y: y + 7.5 },
                                radiusX: 2.8,
                                radiusY: 2.8,
                            },
                            &pb,
                        );
                    }
                    let state_str = if p.generating > 0 {
                        if zh { format!("生成 {}", p.generating) } else { format!("gen {}", p.generating) }
                    } else if p.tools > 0 {
                        if zh { format!("工具 {}", p.tools) } else { format!("tools {}", p.tools) }
                    } else {
                        String::new()
                    };
                    let lhs = if state_str.is_empty() {
                        format!("{} ({:.0}%)", p.display_name, p.share_percent)
                    } else {
                        format!("{} · {} ({:.0}%)", p.display_name, state_str, p.share_percent)
                    };
                    draw_text(
                        rt,
                        &lhs,
                        &self.font_row,
                        D2D_RECT_F {
                            left: 24.0,
                            top: y,
                            right: lw - 108.0,
                            bottom: y + 15.0,
                        },
                        rgba(226, 232, 240, 0.94),
                    );
                    let rhs = match p.last_response_tok_s {
                        Some(llm) if llm > 0.1 => format!("{:.1} ({:.0} LLM)", p.window_tok_s, llm),
                        _ => format!("{:.1} tok/s", p.window_tok_s),
                    };
                    draw_text(
                        rt,
                        &rhs,
                        &self.font_row_r,
                        D2D_RECT_F {
                            left: lw - 110.0,
                            top: y,
                            right: lw - 13.0,
                            bottom: y + 15.0,
                        },
                        rgba(241, 245, 249, 0.96),
                    );
                    y += 19.0;
                }
            } else {
                draw_text(
                    rt,
                    if zh { "当前无活跃生成会话" } else { "No active generation sessions" },
                    &self.font_small,
                    D2D_RECT_F {
                        left: 13.0,
                        top: y + 2.0,
                        right: lw - 13.0,
                        bottom: y + 18.0,
                    },
                    rgba(148, 163, 184, 0.78),
                );
            }

            // Today / All-time Token Ledger strip anchored cleanly above footer
            let foot_y = lh - 24.0;
            let ledger_y = foot_y - 26.0;
            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None) {
                rt.DrawLine(
                    Vector2 { X: 13.0, Y: ledger_y - 4.0 },
                    Vector2 { X: lw - 13.0, Y: ledger_y - 4.0 },
                    &div,
                    0.8,
                    None,
                );
            }
            let usd_part = tokens
                .today_usd_estimate
                .filter(|&u| u > 0.005)
                .map(|u| {
                    let plus = if tokens.today_cost_partial { "+" } else { "" };
                    if u >= 100.0 {
                        format!(" · ≈${u:.0}{plus}")
                    } else {
                        format!(" · ≈${u:.2}{plus}")
                    }
                })
                .unwrap_or_default();
            let ledger_txt = if zh {
                format!(
                    "今日 {} · 累计 {}{}",
                    fmt_tokens_short(tokens.today_total),
                    fmt_tokens_short(tokens.all_time_total),
                    usd_part
                )
            } else {
                format!(
                    "Today {} · Total {}{}",
                    fmt_tokens_short(tokens.today_total),
                    fmt_tokens_short(tokens.all_time_total),
                    usd_part
                )
            };
            draw_text(
                rt,
                &ledger_txt,
                &self.font_small,
                D2D_RECT_F {
                    left: 13.0,
                    top: ledger_y + 1.0,
                    right: lw - 13.0,
                    bottom: ledger_y + 17.0,
                },
                rgba(203, 213, 225, 0.92),
            );

            // Footer
            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.07), None) {
                rt.DrawLine(
                    Vector2 { X: 12.0, Y: foot_y },
                    Vector2 { X: lw - 12.0, Y: foot_y },
                    &div,
                    0.8,
                    None,
                );
            }
            draw_text(
                rt,
                if zh { "点击展开完整用量面板" } else { "Click for full Usage panel" },
                &self.font_footer,
                D2D_RECT_F {
                    left: 10.0,
                    top: foot_y + 3.0,
                    right: lw - 10.0,
                    bottom: lh - 4.0,
                },
                rgba(148, 163, 184, 0.80),
            );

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
                    Some(self.surface.mem_dc),
                    Some(&src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
                self.last_sig = sig;
            } else {
                self.rt = None;
                self.icons.clear();
                self.last_sig = 0;
            }
            let _ = ReleaseDC(None, screen_dc);
        }
    }

    #[allow(dead_code)]
    pub fn logical_size_router(_router: &RouterOverview) -> (i32, i32) {
        Self::unified_logical_size()
    }

    /// Dedicated instant (<4ms) Native D2D Router Hover Preview Card — zero WebView2 boot latency,
    /// unified dimensions, and live slot occupation summary!
    pub fn paint_router(
        &mut self,
        hwnd: HWND,
        dpi: u32,
        router: &RouterOverview,
        router_scope: &str,
        palette: &str,
        zh: bool,
    ) {
        let mut rc = RECT::default();
        unsafe {
            if GetClientRect(hwnd, &mut rc).is_err() {
                return;
            }
        }
        let pw = (rc.right - rc.left).max(1) as u32;
        let ph = (rc.bottom - rc.top).max(1) as u32;
        let today_str = Local::now().format("%Y-%m-%d").to_string();
        let sig = compute_router_preview_sig(router, router_scope, &today_str, pw, ph, dpi, palette, zh);
        if sig == self.last_sig && sig != 0 {
            return;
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
            let (mut bg_top, mut bg_bot, border_col) = palette_gradient(palette);
            bg_top.a = 0.97;
            bg_bot.a = 0.98;
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: bg_top,
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: bg_bot,
                },
            ];
            if let Ok(sc) =
                rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: 0.0, Y: 1.0 },
                    endPoint: Vector2 { X: 0.0, Y: lh - 1.0 },
                };
                if let Ok(grad) = rt.CreateLinearGradientBrush(&props, None, &sc) {
                    rt.FillRoundedRectangle(&card, &grad);
                }
            } else if let Ok(bg) = rt.CreateSolidColorBrush(&bg_bot, None) {
                rt.FillRoundedRectangle(&card, &bg);
            }
            if let Ok(bd) = rt.CreateSolidColorBrush(&border_col, None) {
                rt.DrawRoundedRectangle(&card, &bd, 1.0, None);
            }

            let dot_col = if !router.available {
                rgba(236, 107, 126, 0.96)
            } else {
                match router.state.as_str() {
                    "running" => rgba(76, 195, 168, 1.0),
                    "queued" => rgba(122, 162, 247, 1.0),
                    _ => rgba(148, 163, 184, 0.88),
                }
            };
            let state_lbl = if !router.available {
                if zh { "未连接" } else { "Offline" }
            } else {
                match router.state.as_str() {
                    "running" => if zh { "运行中" } else { "Running" },
                    "queued" => if zh { "排队中" } else { "Queued" },
                    "idle" => if zh { "空闲" } else { "Idle" },
                    other => other,
                }
            };

            let mut y = 11.0f32;
            if let Ok(db) = rt.CreateSolidColorBrush(&dot_col, None) {
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 {
                            X: 17.0,
                            Y: y + 8.5,
                        },
                        radiusX: 3.6,
                        radiusY: 3.6,
                    },
                    &db,
                );
            }
            draw_text(
                rt,
                &format!("Router · {state_lbl}"),
                &self.font_title,
                D2D_RECT_F {
                    left: 26.0,
                    top: y,
                    right: lw - 108.0,
                    bottom: y + 17.0,
                },
                rgba(247, 248, 250, 1.0),
            );
            let counts = if zh {
                format!("运行 {} · 排队 {}", router.running_count, router.queued_count)
            } else {
                format!("Run {} · Queue {}", router.running_count, router.queued_count)
            };
            draw_text(
                rt,
                &counts,
                &self.font_row_r,
                D2D_RECT_F {
                    left: lw - 115.0,
                    top: y + 1.0,
                    right: lw - 13.0,
                    bottom: y + 16.0,
                },
                dot_col,
            );
            y += 23.0;

            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.09), None) {
                rt.DrawLine(
                    Vector2 { X: 12.0, Y: y },
                    Vector2 { X: lw - 12.0, Y: y },
                    &div,
                    1.0,
                    None,
                );
            }
            y += 7.0;

            let foot_y = lh - 24.0;
            let content_max_y = foot_y - 4.0;

            if !router.available {
                let err = router.error.as_deref().unwrap_or(if zh {
                    "Router 本地服务未启动 (127.0.0.1:18761)"
                } else {
                    "Local Router daemon offline"
                });
                draw_text(
                    rt,
                    err,
                    &self.font_sub,
                    D2D_RECT_F {
                        left: 13.0,
                        top: y + 6.0,
                        right: lw - 13.0,
                        bottom: y + 32.0,
                    },
                    rgba(236, 107, 126, 0.94),
                );
            } else {
                // Occupied Time summary card (matches RouterHistoryMetricsStrip: 总占用 / 均占 / 执行 / 清理 / 准备 / 未拆分)
                let dur_sum =
                    RouterDurationSummary::from_days(&router.history_days, router_scope, &today_str);
                let all_sum = if dur_sum.occupied_seconds <= 0.0
                    && router_scope.eq_ignore_ascii_case("today")
                {
                    Some(RouterDurationSummary::from_days(&router.history_days, "all", &today_str))
                } else {
                    None
                };
                let scope_lbl = if router_scope.eq_ignore_ascii_case("today") {
                    if zh { "今日总占用" } else { "Today Occupied" }
                } else if zh {
                    "全部总占用"
                } else {
                    "All Occupied"
                };

                let box_t = y;
                let box_h = 48.0f32;
                let box_b = box_t + box_h;
                let occ_box = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 12.0,
                        top: box_t,
                        right: lw - 12.0,
                        bottom: box_b,
                    },
                    radiusX: 7.0,
                    radiusY: 7.0,
                };
                if let Ok(ob) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.045), None) {
                    rt.FillRoundedRectangle(&occ_box, &ob);
                }
                if let Ok(oe) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.09), None) {
                    rt.DrawRoundedRectangle(&occ_box, &oe, 0.75, None);
                }

                if dur_sum.occupied_seconds > 0.0 {
                    let occ_txt = format!(
                        "{scope_lbl} {}",
                        fmt_slot_duration(dur_sum.occupied_seconds)
                    );
                    draw_text(
                        rt,
                        &occ_txt,
                        &self.font_row,
                        D2D_RECT_F {
                            left: 20.0,
                            top: box_t + 4.0,
                            right: lw - 122.0,
                            bottom: box_t + 19.0,
                        },
                        rgba(148, 197, 255, 1.0),
                    );
                    let rhs_occ = match dur_sum.avg_occupied_seconds {
                        Some(avg) => {
                            if zh {
                                format!("均占 {} · {}条", fmt_slot_duration(avg), dur_sum.total)
                            } else {
                                format!("avg {} · {}", fmt_slot_duration(avg), dur_sum.total)
                            }
                        }
                        None => {
                            if zh {
                                format!("{} 条", dur_sum.total)
                            } else {
                                format!("{} runs", dur_sum.total)
                            }
                        }
                    };
                    draw_text(
                        rt,
                        &rhs_occ,
                        &self.font_row_r,
                        D2D_RECT_F {
                            left: lw - 134.0,
                            top: box_t + 4.0,
                            right: lw - 20.0,
                            bottom: box_t + 19.0,
                        },
                        rgba(226, 232, 240, 0.92),
                    );

                    // Stacked proportional occupancy rail
                    let rail_l = 20.0f32;
                    let rail_w = lw - 40.0;
                    let rail_t = box_t + 22.0;
                    let rail_b = rail_t + 5.0;
                    let rail = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: rail_l,
                            top: rail_t,
                            right: rail_l + rail_w,
                            bottom: rail_b,
                        },
                        radiusX: 2.5,
                        radiusY: 2.5,
                    };
                    if let Ok(rb) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.10), None) {
                        rt.FillRoundedRectangle(&rail, &rb);
                    }
                    let denom = (dur_sum.editor_active_seconds
                        + dur_sum.cleanup_seconds
                        + dur_sum.other_seconds
                        + dur_sum.unmeasured_seconds)
                        .max(dur_sum.occupied_seconds)
                        .max(1.0);
                    let segs = [
                        (
                            if zh { "执行" } else { "Exec" },
                            dur_sum.editor_active_seconds,
                            rgba(76, 195, 168, 0.96),
                        ),
                        (
                            if zh { "清理" } else { "Clean" },
                            dur_sum.cleanup_seconds,
                            rgba(230, 181, 102, 0.96),
                        ),
                        (
                            if zh { "准备" } else { "Prep" },
                            dur_sum.other_seconds,
                            rgba(122, 162, 247, 0.96),
                        ),
                        (
                            if zh { "未拆分" } else { "Other" },
                            dur_sum.unmeasured_seconds,
                            rgba(148, 163, 184, 0.72),
                        ),
                    ];
                    let mut sx = rail_l;
                    let mut legend_parts: Vec<String> = Vec::new();
                    for (lbl, secs, col) in segs {
                        if secs <= 0.05 {
                            continue;
                        }
                        let frac = (secs / denom).clamp(0.0, 1.0) as f32;
                        let sw = (rail_w * frac).min((rail_l + rail_w - sx).max(0.0));
                        if sw >= 1.5 {
                            let seg_r = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: sx,
                                    top: rail_t,
                                    right: sx + sw,
                                    bottom: rail_b,
                                },
                                radiusX: 2.0,
                                radiusY: 2.0,
                            };
                            if let Ok(sb) = rt.CreateSolidColorBrush(&col, None) {
                                rt.FillRoundedRectangle(&seg_r, &sb);
                            }
                            sx += sw;
                        }
                        let pct = (secs / denom * 100.0).round() as i64;
                        legend_parts.push(format!("{lbl} {} ({pct}%)", fmt_slot_duration(secs)));
                    }
                    let legend_line = if legend_parts.is_empty() {
                        if zh {
                            format!("成功 {} · 失败 {}", dur_sum.completed, dur_sum.failed)
                        } else {
                            format!("OK {} · Fail {}", dur_sum.completed, dur_sum.failed)
                        }
                    } else {
                        legend_parts.join(" · ")
                    };
                    draw_text(
                        rt,
                        &legend_line,
                        &self.font_small,
                        D2D_RECT_F {
                            left: 20.0,
                            top: box_t + 30.0,
                            right: lw - 20.0,
                            bottom: box_b - 3.0,
                        },
                        rgba(186, 198, 218, 0.90),
                    );
                } else {
                    let empty_title = if zh {
                        format!("{scope_lbl} 0s")
                    } else {
                        format!("{scope_lbl} 0s")
                    };
                    draw_text(
                        rt,
                        &empty_title,
                        &self.font_row,
                        D2D_RECT_F {
                            left: 20.0,
                            top: box_t + 6.0,
                            right: lw - 20.0,
                            bottom: box_t + 22.0,
                        },
                        rgba(148, 163, 184, 0.92),
                    );
                    let hint = match all_sum.filter(|a| a.occupied_seconds > 0.0) {
                        Some(a) if zh => format!(
                            "今日暂无已结束任务 · 累计总占用 {}（{}条）",
                            fmt_slot_duration(a.occupied_seconds),
                            a.total
                        ),
                        Some(a) => format!(
                            "No finished runs today · All-time {} ({} runs)",
                            fmt_slot_duration(a.occupied_seconds),
                            a.total
                        ),
                        None if zh => "暂无历史占用时长统计".into(),
                        None => "No slot occupancy history yet".into(),
                    };
                    draw_text(
                        rt,
                        &hint,
                        &self.font_small,
                        D2D_RECT_F {
                            left: 20.0,
                            top: box_t + 25.0,
                            right: lw - 20.0,
                            bottom: box_b - 5.0,
                        },
                        rgba(148, 163, 184, 0.80),
                    );
                }
                y = box_b + 7.0;

                let now_epoch = Utc::now().timestamp_millis() as f64 / 1000.0;
                // Map slotId -> active verify task (displayName, phase, startedAt)
                let mut active_by_slot: HashMap<&str, (&str, &str, Option<f64>)> = HashMap::new();
                if let Some(act_arr) = router
                    .verify_overview
                    .as_ref()
                    .and_then(|v| v.get("active"))
                    .and_then(|a| a.as_array())
                {
                    for a in act_arr {
                        if let Some(sid) = a.get("slotId").and_then(|v| v.as_str()) {
                            let task = a
                                .get("displayName")
                                .or_else(|| a.get("sourceTaskId"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let phase = a.get("phase").and_then(|v| v.as_str()).unwrap_or("");
                            let started = a
                                .get("startedAt")
                                .or_else(|| a.get("createdAt"))
                                .and_then(|v| v.as_f64());
                            active_by_slot.insert(sid, (task, phase, started));
                        }
                    }
                }

                // Active Editor tasks (direct core: top-level requestId OR nested current)
                let active_runs: Vec<(&serde_json::Value, &serde_json::Value)> = router
                    .active_views
                    .iter()
                    .filter_map(|av| direct_view_active_request(av).map(|cur| (av, cur)))
                    .take(2)
                    .collect();
                if !active_runs.is_empty() && y + 32.0 <= content_max_y {
                    draw_text(
                        rt,
                        if zh { "正在执行" } else { "Active" },
                        &self.font_small,
                        D2D_RECT_F {
                            left: 13.0,
                            top: y,
                            right: lw - 13.0,
                            bottom: y + 13.0,
                        },
                        rgba(148, 163, 184, 0.88),
                    );
                    y += 15.0;
                    for (av, cur) in active_runs {
                        if y + 17.0 > content_max_y {
                            break;
                        }
                        let proj = av
                            .get("projectName")
                            .or_else(|| av.get("project"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("Editor");
                        let task = cur
                            .get("displayName")
                            .or_else(|| cur.get("headline"))
                            .or_else(|| cur.get("task"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("running");
                        let elapsed_txt = cur
                            .get("elapsedSeconds")
                            .and_then(|v| v.as_f64())
                            .map(fmt_elapsed_short)
                            .or_else(|| {
                                cur.get("startedAt")
                                    .and_then(|v| v.as_f64())
                                    .map(|st| fmt_elapsed_short((now_epoch - st).max(0.0)))
                            })
                            .unwrap_or_else(|| {
                                cur.get("phase")
                                    .or_else(|| cur.get("state"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("running")
                                    .to_string()
                            });
                        draw_text(
                            rt,
                            &format!("{proj} · {task}"),
                            &self.font_row,
                            D2D_RECT_F {
                                left: 13.0,
                                top: y,
                                right: lw - 84.0,
                                bottom: y + 15.0,
                            },
                            rgba(232, 238, 248, 0.96),
                        );
                        draw_text(
                            rt,
                            &elapsed_txt,
                            &self.font_row_r,
                            D2D_RECT_F {
                                left: lw - 88.0,
                                top: y,
                                right: lw - 13.0,
                                bottom: y + 15.0,
                            },
                            rgba(76, 195, 168, 0.98),
                        );
                        y += 17.0;
                    }
                    y += 3.0;
                }

                // Determine waiting queue presence so we reserve vertical rows cleanly inside fixed card height
                let queued = router
                    .verify_overview
                    .as_ref()
                    .and_then(|v| v.get("queued"))
                    .and_then(|q| q.as_array());
                let queue_len = queued.map(|q| q.len()).unwrap_or(0);
                let queue_reserve = if queue_len > 0 { 52.0f32 } else { 0.0f32 };

                // Verify slots (busy/running slots prioritized first, strictly bounded inside card!)
                let slots = router
                    .verify_overview
                    .as_ref()
                    .and_then(|v| v.get("slots"))
                    .and_then(|s| s.as_array());
                if let Some(arr) = slots {
                    if !arr.is_empty() && y + 32.0 <= content_max_y - queue_reserve {
                        let mut ordered: Vec<&serde_json::Value> = arr.iter().collect();
                        ordered.sort_by_key(|s| {
                            let st = s.get("state").and_then(|v| v.as_str()).unwrap_or("idle");
                            match st {
                                "dirty_blocked" | "offline" => 0u8,
                                "running" | "busy" | "verifying" | "leased" => 1u8,
                                "cleanup" | "reclaiming" => 2u8,
                                _ => 3u8,
                            }
                        });
                        let max_slot_rows = (((content_max_y - queue_reserve - y - 15.0) / 18.0)
                            .floor() as usize)
                            .clamp(1, 5);
                        let shown_slots = ordered.len().min(max_slot_rows);
                        let slot_hdr = if ordered.len() > shown_slots {
                            format!(
                                "{} ({}/{})",
                                if zh { "验证槽位" } else { "Verify Slots" },
                                shown_slots,
                                ordered.len()
                            )
                        } else {
                            format!(
                                "{} ({})",
                                if zh { "验证槽位" } else { "Verify Slots" },
                                ordered.len()
                            )
                        };
                        draw_text(
                            rt,
                            &slot_hdr,
                            &self.font_small,
                            D2D_RECT_F {
                                left: 13.0,
                                top: y,
                                right: lw - 13.0,
                                bottom: y + 13.0,
                            },
                            rgba(148, 163, 184, 0.88),
                        );
                        y += 15.0;
                        for s in ordered.into_iter().take(shown_slots) {
                            let sid = s.get("slotId").and_then(|v| v.as_str()).unwrap_or("");
                            let lbl = s
                                .get("displayLabel")
                                .or_else(|| s.get("slotId"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("slot");
                            let st = s
                                .get("state")
                                .and_then(|v| v.as_str())
                                .unwrap_or("idle");
                            let is_busy = matches!(
                                st,
                                "running" | "busy" | "verifying" | "leased" | "cleanup" | "reclaiming"
                            );
                            let is_alert = matches!(st, "dirty_blocked" | "offline");
                            let act_info = active_by_slot.get(sid).copied();
                            let task_hint = act_info
                                .map(|(t, _, _)| t)
                                .filter(|t| !t.is_empty())
                                .or_else(|| {
                                    s.get("pkgAffinity")
                                        .and_then(|p| p.get("taskId"))
                                        .and_then(|v| v.as_str())
                                        .filter(|_| is_busy)
                                });
                            let left_lbl = match task_hint {
                                Some(t) if !t.is_empty() => format!("{lbl} · {t}"),
                                _ => lbl.to_string(),
                            };
                            let started = act_info
                                .and_then(|(_, _, st_ts)| st_ts)
                                .or_else(|| s.get("leasedAt").and_then(|v| v.as_f64()));
                            let right_s = if is_alert {
                                if st == "dirty_blocked" {
                                    if zh { "阻塞".to_string() } else { "blocked".to_string() }
                                } else if zh {
                                    "离线".to_string()
                                } else {
                                    "offline".to_string()
                                }
                            } else if st == "reclaiming" || st == "cleanup" {
                                if zh { "清理中".to_string() } else { "reclaim".to_string() }
                            } else if is_busy {
                                match started {
                                    Some(ts) => {
                                        let dur = fmt_elapsed_short((now_epoch - ts).max(0.0));
                                        if zh { format!("已跑 {dur}") } else { dur }
                                    }
                                    None => st.to_string(),
                                }
                            } else if zh {
                                "空闲".to_string()
                            } else {
                                st.to_string()
                            };
                            let st_col = if is_alert {
                                rgba(236, 107, 126, 0.98)
                            } else if st == "cleanup" || st == "reclaiming" {
                                rgba(230, 181, 102, 0.98)
                            } else if is_busy {
                                rgba(76, 195, 168, 0.98)
                            } else {
                                rgba(148, 163, 184, 0.78)
                            };
                            draw_text(
                                rt,
                                &left_lbl,
                                &self.font_row,
                                D2D_RECT_F {
                                    left: 13.0,
                                    top: y,
                                    right: lw - 88.0,
                                    bottom: y + 15.0,
                                },
                                rgba(226, 232, 240, 0.95),
                            );
                            draw_text(
                                rt,
                                &right_s,
                                &self.font_row_r,
                                D2D_RECT_F {
                                    left: lw - 92.0,
                                    top: y,
                                    right: lw - 13.0,
                                    bottom: y + 15.0,
                                },
                                st_col,
                            );
                            y += 18.0;
                        }
                        y += 3.0;
                    }
                }

                // Waiting queue top items (strictly bounded above footer!)
                if let Some(qarr) = queued {
                    if !qarr.is_empty() && y + 30.0 <= content_max_y {
                        draw_text(
                            rt,
                            &format!(
                                "{} ({})",
                                if zh { "等待队列" } else { "Waiting Queue" },
                                qarr.len()
                            ),
                            &self.font_small,
                            D2D_RECT_F {
                                left: 13.0,
                                top: y,
                                right: lw - 13.0,
                                bottom: y + 13.0,
                            },
                            rgba(148, 163, 184, 0.88),
                        );
                        y += 15.0;
                        let max_q_rows = (((content_max_y - y) / 17.0).floor() as usize).clamp(1, 4);
                        for q in qarr.iter().take(max_q_rows) {
                            let target = q
                                .get("repoBranchKey")
                                .or_else(|| q.get("target"))
                                .or_else(|| q.get("project"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let task = q
                                .get("displayName")
                                .or_else(|| q.get("task"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let left_txt = if !target.is_empty() && !task.is_empty() {
                                format!("{target} · {task}")
                            } else if !task.is_empty() {
                                task.to_string()
                            } else {
                                target.to_string()
                            };
                            let wait_secs = q
                                .get("createdAt")
                                .or_else(|| q.get("updatedAt"))
                                .and_then(|v| v.as_f64())
                                .map(|c| (now_epoch - c).max(0.0));
                            let (wait_txt, wait_col) = match wait_secs {
                                Some(w) => {
                                    let d = fmt_elapsed_short(w);
                                    let txt = if zh { format!("等 {d}") } else { format!("wait {d}") };
                                    let col = if w >= 600.0 {
                                        rgba(230, 181, 102, 0.98)
                                    } else {
                                        rgba(122, 162, 247, 0.96)
                                    };
                                    (txt, col)
                                }
                                None => (
                                    q.get("verifyKind")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                    rgba(122, 162, 247, 0.94),
                                ),
                            };
                            draw_text(
                                rt,
                                &left_txt,
                                &self.font_sub,
                                D2D_RECT_F {
                                    left: 13.0,
                                    top: y,
                                    right: lw - 78.0,
                                    bottom: y + 15.0,
                                },
                                rgba(226, 232, 240, 0.92),
                            );
                            draw_text(
                                rt,
                                &wait_txt,
                                &self.font_row_r,
                                D2D_RECT_F {
                                    left: lw - 82.0,
                                    top: y,
                                    right: lw - 13.0,
                                    bottom: y + 15.0,
                                },
                                wait_col,
                            );
                            y += 17.0;
                        }
                    }
                } else if router.queued_count == 0 && router.running_count == 0 && y + 18.0 <= content_max_y {
                    draw_text(
                        rt,
                        if zh { "当前无运行或排队任务" } else { "No running or queued tasks" },
                        &self.font_sub,
                        D2D_RECT_F {
                            left: 13.0,
                            top: y,
                            right: lw - 13.0,
                            bottom: y + 18.0,
                        },
                        rgba(148, 163, 184, 0.85),
                    );
                }
            }

            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.07), None) {
                rt.DrawLine(
                    Vector2 { X: 12.0, Y: foot_y },
                    Vector2 { X: lw - 12.0, Y: foot_y },
                    &div,
                    0.8,
                    None,
                );
            }
            let footer = if zh {
                "点击打开完整 Router 实时看板"
            } else {
                "Click to open live Router board"
            };
            draw_text(
                rt,
                footer,
                &self.font_footer,
                D2D_RECT_F {
                    left: 8.0,
                    top: foot_y + 3.0,
                    right: lw - 8.0,
                    bottom: lh - 4.0,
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
                self.last_sig = sig;
            } else {
                self.rt = None;
                self.icons.clear();
                self.last_sig = 0;
            }
            let _ = ReleaseDC(None, screen_dc);
        }
    }

    /// Dedicated instant (<4ms) Native D2D System Metrics Hover Card (`C M D G N`),
    /// completely separate from the `tok/s` Usage board!
    pub fn paint_system(
        &mut self,
        hwnd: HWND,
        dpi: u32,
        sys: &SystemMetricsSnapshot,
        palette: &str,
        zh: bool,
    ) {
        let mut rc = RECT::default();
        unsafe {
            if GetClientRect(hwnd, &mut rc).is_err() {
                return;
            }
        }
        let pw = (rc.right - rc.left).max(1) as u32;
        let ph = (rc.bottom - rc.top).max(1) as u32;
        let sig = compute_system_preview_sig(sys, pw, ph, dpi, palette, zh);
        if sig == self.last_sig && sig != 0 {
            return;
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
            let (mut bg_top, mut bg_bot, border_col) = palette_gradient(palette);
            bg_top.a = 0.97;
            bg_bot.a = 0.98;
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: bg_top,
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: bg_bot,
                },
            ];
            if let Ok(sc) =
                rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: 0.0, Y: 1.0 },
                    endPoint: Vector2 { X: 0.0, Y: lh - 1.0 },
                };
                if let Ok(grad) = rt.CreateLinearGradientBrush(&props, None, &sc) {
                    rt.FillRoundedRectangle(&card, &grad);
                }
            } else if let Ok(bg) = rt.CreateSolidColorBrush(&bg_bot, None) {
                rt.FillRoundedRectangle(&card, &bg);
            }
            if let Ok(bd) = rt.CreateSolidColorBrush(&border_col, None) {
                rt.DrawRoundedRectangle(&card, &bd, 1.0, None);
            }

            // Header
            let mut y = 11.0f32;
            if let Ok(dot) = rt.CreateSolidColorBrush(&rgba(122, 162, 247, 1.0), None) {
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 {
                            X: 17.0,
                            Y: y + 8.5,
                        },
                        radiusX: 3.5,
                        radiusY: 3.5,
                    },
                    &dot,
                );
            }
            draw_text(
                rt,
                if zh { "本机性能监控" } else { "System Metrics" },
                &self.font_title,
                D2D_RECT_F {
                    left: 26.0,
                    top: y,
                    right: lw - 70.0,
                    bottom: y + 17.0,
                },
                rgba(247, 248, 250, 1.0),
            );
            draw_text(
                rt,
                if zh { "1s 实时" } else { "Live 1s" },
                &self.font_row_r,
                D2D_RECT_F {
                    left: lw - 80.0,
                    top: y + 1.0,
                    right: lw - 13.0,
                    bottom: y + 16.0,
                },
                rgba(148, 163, 184, 0.85),
            );
            y += 23.0;

            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.09), None) {
                rt.DrawLine(
                    Vector2 { X: 12.0, Y: y },
                    Vector2 { X: lw - 12.0, Y: y },
                    &div,
                    1.0,
                    None,
                );
            }
            y += 8.0;

            let net_speed = format!(
                "↓ {}/s · ↑ {}/s",
                fmt_bytes_short(sys.net_rx_bps.unwrap_or(0.0)),
                fmt_bytes_short(sys.net_tx_bps.unwrap_or(0.0))
            );
            let cpu_val = match (sys.cpu_percent, sys.logical_cpus) {
                (Some(v), c) if c > 0 => format!("{v:.0}% · {c}T"),
                (Some(v), _) => format!("{v:.0}%"),
                _ => "—".into(),
            };
            let mem_val = match (sys.memory_percent, sys.memory_total_bytes) {
                (Some(v), tot) if tot > 0 => format!(
                    "{v:.0}% · {:.1}/{:.0} GB",
                    sys.memory_used_bytes as f64 / 1_073_741_824.0,
                    tot as f64 / 1_073_741_824.0
                ),
                (Some(v), _) => format!("{v:.0}%"),
                _ => "—".into(),
            };
            let disk_val = match (sys.disk_percent, sys.disk_read_bps, sys.disk_write_bps) {
                (Some(v), r, w) if r.is_some() || w.is_some() => format!(
                    "{v:.0}% · R {} · W {}",
                    fmt_bytes_short(r.unwrap_or(0.0)),
                    fmt_bytes_short(w.unwrap_or(0.0))
                ),
                (Some(v), _, _) => format!("{v:.0}%"),
                _ => "—".into(),
            };
            let gpu_val = match (sys.gpu_percent, sys.gpu_top_engine.as_deref()) {
                (Some(v), Some(eng)) if !eng.is_empty() => format!("{v:.0}% · {eng}"),
                (Some(v), _) => format!("{v:.0}%"),
                _ => "—".into(),
            };
            let rows: [(&str, &str, Option<f64>, String); 5] = [
                ("C", "CPU", sys.cpu_percent, cpu_val),
                ("M", if zh { "内存" } else { "RAM" }, sys.memory_percent, mem_val),
                ("D", if zh { "磁盘" } else { "Disk" }, sys.disk_percent, disk_val),
                ("G", "GPU", sys.gpu_percent, gpu_val),
                (
                    "N",
                    if zh { "网络" } else { "Net" },
                    sys.net_util_percent,
                    net_speed,
                ),
            ];

            let track_w = lw - 26.0;
            for (tag, name, pct, val_str) in rows {
                let col = pct.map(load_color).unwrap_or(rgba(148, 163, 184, 0.55));
                // Compact letter tag pill (C / M / D / G / N)
                let badge = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 13.0,
                        top: y + 1.0,
                        right: 27.0,
                        bottom: y + 14.5,
                    },
                    radiusX: 3.5,
                    radiusY: 3.5,
                };
                let mut bg_tag = col;
                bg_tag.a = 0.20;
                if let Ok(tb) = rt.CreateSolidColorBrush(&bg_tag, None) {
                    rt.FillRoundedRectangle(&badge, &tb);
                }
                draw_text(
                    rt,
                    tag,
                    &self.font_footer,
                    badge.rect,
                    col,
                );
                draw_text(
                    rt,
                    name,
                    &self.font_row,
                    D2D_RECT_F {
                        left: 32.0,
                        top: y,
                        right: 92.0,
                        bottom: y + 15.0,
                    },
                    rgba(226, 232, 240, 0.95),
                );
                draw_text(
                    rt,
                    &val_str,
                    &self.font_row_r,
                    D2D_RECT_F {
                        left: 88.0,
                        top: y,
                        right: lw - 13.0,
                        bottom: y + 15.0,
                    },
                    rgba(247, 248, 250, 0.98),
                );
                y += 17.5;

                // Load progress bar
                let track = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 13.0,
                        top: y,
                        right: 13.0 + track_w,
                        bottom: y + 5.5,
                    },
                    radiusX: 2.75,
                    radiusY: 2.75,
                };
                if let Ok(tb) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.10), None) {
                    rt.FillRoundedRectangle(&track, &tb);
                }
                if let Some(v) = pct {
                    let fw = (track_w * (v as f32 / 100.0).clamp(0.0, 1.0))
                        .max(if v > 0.2 { 4.0 } else { 0.0 });
                    if fw > 0.0 {
                        let fill = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: 13.0,
                                top: y,
                                right: 13.0 + fw,
                                bottom: y + 5.5,
                            },
                            radiusX: 2.75,
                            radiusY: 2.75,
                        };
                        if let Ok(fb) = rt.CreateSolidColorBrush(&col, None) {
                            rt.FillRoundedRectangle(&fill, &fb);
                        }
                    }
                }
                y += 16.5;
            }

            // Network cumulative total + Top process summary anchored cleanly above footer
            let foot_y = lh - 24.0;
            let tot_y = foot_y - 38.0;
            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None) {
                rt.DrawLine(
                    Vector2 { X: 13.0, Y: tot_y - 3.0 },
                    Vector2 { X: lw - 13.0, Y: tot_y - 3.0 },
                    &div,
                    0.8,
                    None,
                );
            }
            let tot = sys.net_total_rx_bytes.saturating_add(sys.net_total_tx_bytes);
            let since_str = sys
                .net_since
                .map(|s| format!(" · {}起", s.with_timezone(&Local).format("%m-%d")))
                .unwrap_or_default();
            let tot_line = if zh {
                format!(
                    "累计 {} ({}网卡{}) · ↓{} ↑{}",
                    fmt_bytes_short(tot as f64),
                    sys.net_interfaces,
                    since_str,
                    fmt_bytes_short(sys.net_total_rx_bytes as f64),
                    fmt_bytes_short(sys.net_total_tx_bytes as f64)
                )
            } else {
                format!(
                    "Total {} ({} NIC) · ↓{} ↑{}",
                    fmt_bytes_short(tot as f64),
                    sys.net_interfaces,
                    fmt_bytes_short(sys.net_total_rx_bytes as f64),
                    fmt_bytes_short(sys.net_total_tx_bytes as f64)
                )
            };
            draw_text(
                rt,
                &tot_line,
                &self.font_small,
                D2D_RECT_F {
                    left: 13.0,
                    top: tot_y,
                    right: lw - 13.0,
                    bottom: tot_y + 15.0,
                },
                rgba(186, 198, 218, 0.90),
            );
            let proc_line = if let Some(top) = sys.top_processes.first() {
                let cnt = if top.count > 1 {
                    format!(" ×{}", top.count)
                } else {
                    String::new()
                };
                format!(
                    "Top: {}{} · CPU {:.0}% · RAM {}",
                    top.name,
                    cnt,
                    top.cpu_percent,
                    fmt_bytes_short(top.memory_bytes as f64)
                )
            } else if zh {
                "Top 进程采集中...".into()
            } else {
                "Sampling top processes...".into()
            };
            draw_text(
                rt,
                &proc_line,
                &self.font_small,
                D2D_RECT_F {
                    left: 13.0,
                    top: tot_y + 16.0,
                    right: lw - 13.0,
                    bottom: tot_y + 32.0,
                },
                rgba(148, 163, 184, 0.88),
            );

            // Footer
            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.07), None) {
                rt.DrawLine(
                    Vector2 { X: 12.0, Y: foot_y },
                    Vector2 { X: lw - 12.0, Y: foot_y },
                    &div,
                    0.8,
                    None,
                );
            }
            let footer = if zh {
                "点击打开资源与吞吐详情 · 移至 tok/s 查看吞吐"
            } else {
                "Click for usage board · Hover tok/s for throughput"
            };
            draw_text(
                rt,
                footer,
                &self.font_footer,
                D2D_RECT_F {
                    left: 8.0,
                    top: foot_y + 3.0,
                    right: lw - 8.0,
                    bottom: lh - 4.0,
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
                self.last_sig = sig;
            } else {
                self.rt = None;
                self.icons.clear();
                self.last_sig = 0;
            }
            let _ = ReleaseDC(None, screen_dc);
        }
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
        let sig = compute_ring_preview_sig(ring, pw, ph, dpi, palette, zh);
        if sig == self.last_sig && sig != 0 {
            return;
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
            let (mut bg_top, mut bg_bot, border_col) = palette_gradient(palette);
            bg_top.a = 0.97;
            bg_bot.a = 0.98;
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: bg_top },
                D2D1_GRADIENT_STOP { position: 1.0, color: bg_bot },
            ];
            if let Ok(sc) =
                rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: 0.0, Y: 1.0 },
                    endPoint: Vector2 { X: 0.0, Y: lh - 1.0 },
                };
                if let Ok(grad) = rt.CreateLinearGradientBrush(&props, None, &sc) {
                    rt.FillRoundedRectangle(&card, &grad);
                }
            } else if let Ok(bg) = rt.CreateSolidColorBrush(&bg_bot, None) {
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

            let foot_y = lh - 24.0;
            let content_max_y = foot_y - 4.0;
            let compact_rows = ring.windows.len() >= 4;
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
                for (w_idx, w) in ring.windows.iter().take(4).enumerate() {
                    if y + 28.0 > content_max_y {
                        break;
                    }
                    y = self.draw_preview_window(
                        rt,
                        &ring.provider,
                        w,
                        w_idx > 0,
                        compact_rows,
                        lw,
                        y,
                        accent_col,
                        now,
                        zh,
                    );
                }
            }

            if let Some(rc) = &ring.reset_cards {
                if rc.available_count > 0 && y + 16.0 <= content_max_y {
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
                        rgba(122, 162, 247, 0.96),
                    );
                    y += 18.0;
                }
            }

            if let Some(err) = &ring.error {
                if y + 16.0 <= content_max_y {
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
                        rgba(236, 107, 126, 0.96),
                    );
                }
            }

            // Footer divider + hint
            if let Ok(div) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.07), None) {
                rt.DrawLine(
                    Vector2 { X: 12.0, Y: foot_y },
                    Vector2 { X: lw - 12.0, Y: foot_y },
                    &div,
                    0.8,
                    None,
                );
            }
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
                    top: foot_y + 3.0,
                    right: lw - 8.0,
                    bottom: lh - 4.0,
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
                self.last_sig = sig;
            } else {
                self.rt = None;
                self.icons.clear();
                self.last_sig = 0;
            }
            let _ = ReleaseDC(None, screen_dc);
        }
    }

    unsafe fn draw_preview_window(
        &self,
        rt: &ID2D1DCRenderTarget,
        provider: &str,
        w: &QuotaWindow,
        is_secondary: bool,
        compact: bool,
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
        y += if compact { 16.5 } else { 18.5 };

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
                let col = ring_color(provider, Some(r), is_secondary);
                let _ = accent;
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
        y += if compact { 9.5 } else { 12.0 };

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
            y += if compact { 14.5 } else { 18.0 };
        } else {
            y += if compact { 4.0 } else { 7.0 };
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
    model.overflow_urgent.hash(&mut h);
    model.dragging_block_id.hash(&mut h);
    model.block_drop_guide_x.map(|v| (v * 2.0).round() as i32).hash(&mut h);
    model.dragging_window.hash(&mut h);
    model.router_enabled.hash(&mut h);
    model.router_state.hash(&mut h);
    model.router_queued.hash(&mut h);
    model.show_system.hash(&mut h);
    model.cpu_pct.map(|v| v.round() as i32).hash(&mut h);
    model.mem_pct.map(|v| v.round() as i32).hash(&mut h);
    model.disk_pct.map(|v| v.round() as i32).hash(&mut h);
    model.gpu_pct.map(|v| v.round() as i32).hash(&mut h);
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
        r.in_use.hash(&mut h);
        r.expected_remaining_percent.map(|v| v.round() as i32).hash(&mut h);
        r.account_index.hash(&mut h);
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
    stroke_w: f32,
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
        rt.DrawGeometry(&geo, brush, stroke_w, stroke);
    }
}

/// Crisp D2D vector chevron (`<` when `point_right == false`, `>` when `true`).
unsafe fn draw_vector_chevron(
    rt: &ID2D1DCRenderTarget,
    cx: f32,
    cy: f32,
    point_right: bool,
    color: D2D1_COLOR_F,
    stroke: &ID2D1StrokeStyle,
) {
    unsafe {
        let Ok(b) = rt.CreateSolidColorBrush(&color, None) else {
            return;
        };
        let dx = if point_right { 2.0 } else { -2.0 };
        let tip = Vector2 { X: cx + dx, Y: cy };
        let top = Vector2 {
            X: cx - dx,
            Y: cy - 3.3,
        };
        let bot = Vector2 {
            X: cx - dx,
            Y: cy + 3.3,
        };
        rt.DrawLine(top, tip, &b, 1.5, stroke);
        rt.DrawLine(tip, bot, &b, 1.5, stroke);
    }
}

/// Harmonized luxury ring color:
/// - Critical <= 15%: Soft Rose Coral (#EC6B7E)
/// - Warning  <= 30%: Champagne Gold  (#E6B566)
/// - Healthy   > 30%: Provider's refined brand accent (outer vs harmonic inner ring tint!)
/// - Unknown:         Cool Titanium Slate
fn ring_color(provider: &str, remaining: Option<f64>, is_secondary: bool) -> D2D1_COLOR_F {
    match remaining {
        Some(v) if v <= 15.0 => rgba(236, 107, 126, 1.0),
        Some(v) if v <= 30.0 => rgba(230, 181, 102, 1.0),
        Some(_) => match (provider.to_ascii_lowercase().as_str(), is_secondary) {
            ("antigravity" | "agy", false) => rgba(115, 157, 245, 1.0), // Luminous Sapphire
            ("antigravity" | "agy", true) => rgba(125, 211, 252, 0.96), // Ice Sky
            ("codex", false) => rgba(69, 191, 163, 1.0),                // Refined Platinum Jade
            ("codex", true) => rgba(124, 217, 197, 0.94),               // Seafoam Silver
            ("grok", false) => rgba(148, 197, 255, 1.0),                // Titanium Sky
            ("grok", true) => rgba(203, 213, 225, 0.94),                // Silver Frost
            ("claude", false) => rgba(226, 149, 120, 1.0),              // Champagne Terracotta
            ("claude", true) => rgba(240, 185, 158, 0.94),              // Warm Sand
            ("cursor", _) => rgba(94, 234, 212, 1.0),                   // Opal Cyan
            ("deepseek", _) => rgba(96, 165, 250, 1.0),                 // Royal Cobalt
            ("copilot", _) => rgba(167, 139, 250, 1.0),                 // Soft Iris
            _ => rgba(122, 162, 247, 1.0),                              // Default Sapphire
        },
        None => rgba(148, 163, 184, 0.80),
    }
}

/// Refined telemetry load color for C/M/D/G/N bars & System Hover Card:
/// Soft Rose > 82%, Champagne Gold 56–82%, Cool Titanium-Sapphire <= 55%.
fn load_color(value: f64) -> D2D1_COLOR_F {
    if value > 82.0 {
        rgba(236, 107, 126, 1.0)
    } else if value > 55.0 {
        rgba(230, 181, 102, 1.0)
    } else {
        rgba(122, 162, 247, 0.96)
    }
}

fn compute_ring_preview_sig(
    ring: &DockRingItem,
    pw: u32,
    ph: u32,
    dpi: u32,
    palette: &str,
    zh: bool,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    1u8.hash(&mut h);
    pw.hash(&mut h);
    ph.hash(&mut h);
    dpi.hash(&mut h);
    palette.hash(&mut h);
    zh.hash(&mut h);
    (Utc::now().timestamp() / 60).hash(&mut h);
    ring.card_key.hash(&mut h);
    ring.provider.hash(&mut h);
    ring.label.hash(&mut h);
    ring.badge.hash(&mut h);
    ring.error.hash(&mut h);
    ring.remaining_percent.map(|v| v.round() as i32).hash(&mut h);
    ring.windows.len().hash(&mut h);
    for w in ring.windows.iter().take(4) {
        w.label.hash(&mut h);
        w.used_percent.map(|v| v.round() as i32).hash(&mut h);
        w.resets_at.map(|t| t.timestamp() / 60).hash(&mut h);
    }
    h.finish()
}

fn compute_system_preview_sig(
    sys: &SystemMetricsSnapshot,
    pw: u32,
    ph: u32,
    dpi: u32,
    palette: &str,
    zh: bool,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    2u8.hash(&mut h);
    pw.hash(&mut h);
    ph.hash(&mut h);
    dpi.hash(&mut h);
    palette.hash(&mut h);
    zh.hash(&mut h);
    sys.cpu_percent.map(|v| v.round() as i32).hash(&mut h);
    sys.memory_percent.map(|v| v.round() as i32).hash(&mut h);
    sys.disk_percent.map(|v| v.round() as i32).hash(&mut h);
    sys.gpu_percent.map(|v| v.round() as i32).hash(&mut h);
    sys.net_util_percent.map(|v| v.round() as i32).hash(&mut h);
    sys.net_rx_bps.map(|v| (v / 1024.0).round() as i64).hash(&mut h);
    sys.net_tx_bps.map(|v| (v / 1024.0).round() as i64).hash(&mut h);
    (sys.net_total_rx_bytes / (1024 * 1024)).hash(&mut h);
    (sys.net_total_tx_bytes / (1024 * 1024)).hash(&mut h);
    h.finish()
}

fn compute_rate_preview_sig(
    rate: &LiveOutputRate,
    tokens: &UnifiedTokenSummary,
    pw: u32,
    ph: u32,
    dpi: u32,
    palette: &str,
    zh: bool,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    4u8.hash(&mut h);
    pw.hash(&mut h);
    ph.hash(&mut h);
    dpi.hash(&mut h);
    palette.hash(&mut h);
    zh.hash(&mut h);
    rate.total_tok_s.map(|v| (v * 10.0).round() as i64).hash(&mut h);
    rate.generating_count.hash(&mut h);
    rate.tools_count.hash(&mut h);
    rate.active_session_count.hash(&mut h);
    for &p in rate.sparkline_60s.iter().rev().take(12) {
        (p.round() as i64).hash(&mut h);
    }
    for pr in rate.providers.iter().take(4) {
        pr.provider_id.hash(&mut h);
        (pr.window_tok_s * 10.0).round().to_bits().hash(&mut h);
        pr.generating.hash(&mut h);
        pr.tools.hash(&mut h);
    }
    (tokens.today_total / 1000).hash(&mut h);
    (tokens.all_time_total / 1_000_000).hash(&mut h);
    tokens
        .today_usd_estimate
        .map(|u| (u * 100.0).round() as i64)
        .hash(&mut h);
    tokens.today_cost_partial.hash(&mut h);
    h.finish()
}

fn fmt_tokens_short(n: i64) -> String {
    let v = n.max(0) as f64;
    if v >= 1_000_000_000_000.0 {
        format!("{:.2}T", v / 1_000_000_000_000.0)
    } else if v >= 1_000_000_000.0 {
        format!("{:.2}B", v / 1_000_000_000.0)
    } else if v >= 1_000_000.0 {
        format!("{:.1}M", v / 1_000_000.0)
    } else if v >= 1_000.0 {
        format!("{:.1}K", v / 1_000.0)
    } else {
        format!("{n}")
    }
}

fn compute_router_preview_sig(
    router: &RouterOverview,
    router_scope: &str,
    today_str: &str,
    pw: u32,
    ph: u32,
    dpi: u32,
    palette: &str,
    zh: bool,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    3u8.hash(&mut h);
    pw.hash(&mut h);
    ph.hash(&mut h);
    dpi.hash(&mut h);
    palette.hash(&mut h);
    zh.hash(&mut h);
    router_scope.hash(&mut h);
    today_str.hash(&mut h);
    router.available.hash(&mut h);
    router.state.hash(&mut h);
    router.running_count.hash(&mut h);
    router.queued_count.hash(&mut h);
    router.error.hash(&mut h);
    let dur = RouterDurationSummary::from_days(&router.history_days, router_scope, today_str);
    dur.total.hash(&mut h);
    (dur.occupied_seconds.round() as i64).hash(&mut h);
    (dur.editor_active_seconds.round() as i64).hash(&mut h);
    if router.running_count > 0 || router.queued_count > 0 {
        Utc::now().timestamp().hash(&mut h);
    }
    if let Some(v) = &router.verify_overview {
        v.get("slots").and_then(|s| s.as_array()).map(|a| a.len()).hash(&mut h);
        v.get("queued").and_then(|q| q.as_array()).map(|a| a.len()).hash(&mut h);
    }
    h.finish()
}

fn compact_balance_chip(bal: &str) -> String {
    let trimmed = bal.trim();
    let sym = trimmed
        .chars()
        .next()
        .filter(|c| matches!(c, '$' | '¥' | '€' | '£'))
        .map(|c| c.to_string())
        .unwrap_or_default();
    let num_str: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if let Ok(v) = num_str.parse::<f64>() {
        if v >= 1000.0 {
            return format!("{sym}{:.0}K", v / 1000.0);
        }
        if v >= 10.0 {
            return format!("{sym}{v:.0}");
        }
        return format!("{sym}{v:.1}");
    }
    trimmed.chars().take(5).collect()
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
        ("opencode", ICON_OPENCODE),
        ("xai", ICON_XAI),
        ("openrouter", ICON_OPENROUTER),
    ];
    for &(name, bytes) in entries {
        if let Some(bmp) = decode_png_to_d2d(rt, bytes) {
            map.insert(name, bmp);
        }
    }
    map
}

fn fmt_elapsed_short(secs: f64) -> String {
    let s = secs.max(0.0).floor() as i64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    }
}

fn fmt_slot_duration(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "0s".into();
    }
    if secs < 10.0 {
        return format!("{secs:.1}s");
    }
    let rounded = secs.round() as i64;
    if rounded < 60 {
        return format!("{rounded}s");
    }
    if rounded < 3600 {
        let m = rounded / 60;
        let rem = rounded % 60;
        return if rem > 0 {
            format!("{m}m{rem}s")
        } else {
            format!("{m}m")
        };
    }
    let mins = (secs / 60.0).round() as i64;
    if mins % 60 == 0 {
        format!("{}h", mins / 60)
    } else {
        format!("{}h{}m", mins / 60, mins % 60)
    }
}

fn fmt_bytes_short(b: f64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b.max(0.0);
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", units[i])
    } else if v >= 10.0 {
        format!("{v:.1} {}", units[i])
    } else {
        format!("{v:.2} {}", units[i])
    }
}

fn decode_png_to_d2d(rt: &ID2D1DCRenderTarget, bytes: &[u8]) -> Option<ID2D1Bitmap> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let w = info.width;
    let h = info.height;
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    let rad = (w.min(h) as f32) * 0.5 - 0.5;
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    let src_bpp = match info.color_type {
        png::ColorType::Rgba => 4usize,
        png::ColorType::Rgb => 3usize,
        _ => return None,
    };
    let slice = &buf[..info.buffer_size()];
    for y in 0..h {
        let dy = y as f32 - cy;
        for x in 0..w {
            let dx = x as f32 - cx;
            // Smooth 1px anti-aliased circular clip so square provider icons (Codex, Grok)
            // render as clean circular medallions inside the dual concentric rings!
            let dist = (dx * dx + dy * dy).sqrt();
            let mask = (rad - dist + 0.5).clamp(0.0, 1.0);
            let idx = ((y * w + x) as usize) * src_bpp;
            let r = slice[idx] as f32;
            let g = slice[idx + 1] as f32;
            let b = slice[idx + 2] as f32;
            let a_src = if src_bpp == 4 {
                slice[idx + 3] as f32
            } else {
                255.0
            };
            let a = (a_src * mask).round().clamp(0.0, 255.0);
            let af = a / 255.0;
            bgra.push((b * af).round().clamp(0.0, 255.0) as u8);
            bgra.push((g * af).round().clamp(0.0, 255.0) as u8);
            bgra.push((r * af).round().clamp(0.0, 255.0) as u8);
            bgra.push(a as u8);
        }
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

fn palette_gradient(palette: &str) -> (D2D1_COLOR_F, D2D1_COLOR_F, D2D1_COLOR_F) {
    match palette.trim().to_ascii_lowercase().as_str() {
        "midnight" => (
            rgba(20, 26, 42, 0.96),
            rgba(11, 14, 24, 0.98),
            rgba(122, 162, 247, 0.24),
        ),
        "navy" => (
            rgba(18, 30, 54, 0.96),
            rgba(10, 17, 34, 0.98),
            rgba(110, 168, 254, 0.26),
        ),
        "plum" => (
            rgba(38, 22, 46, 0.96),
            rgba(22, 12, 29, 0.98),
            rgba(196, 138, 246, 0.25),
        ),
        "slate" => (
            rgba(32, 39, 52, 0.95),
            rgba(21, 26, 36, 0.97),
            rgba(255, 255, 255, 0.18),
        ),
        "obsidian" => (
            rgba(17, 19, 26, 0.97),
            rgba(9, 11, 16, 0.98),
            rgba(255, 255, 255, 0.15),
        ),
        "frost" => (
            rgba(44, 52, 66, 0.89),
            rgba(28, 34, 46, 0.92),
            rgba(255, 255, 255, 0.26),
        ),
        _ => (
            rgba(24, 28, 38, 0.96),
            rgba(15, 18, 26, 0.98),
            rgba(255, 255, 255, 0.17),
        ),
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
    rgba(122, 162, 247, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_model(collapsed: bool) -> DockRenderModel {
        DockRenderModel {
            collapsed,
            show_collapse_overflow: true,
            palette: "midnight".into(),
            block_order: vec!["accounts".into(), "router".into(), "system".into(), "rate".into()],
            visible_rings: vec![DockRingItem {
                card_key: "agy.1".into(),
                provider: "antigravity".into(),
                label: "AGY".into(),
                badge: Some("Ultra".into()),
                account_hint: Some("a@b.com".into()),
                accent: "#60a5fa".into(),
                remaining_percent: Some(90.0),
                secondary_remaining_percent: Some(80.0),
                pace_warning: false,
                weekly_blocked: false,
                has_error: false,
                in_use: true,
                balance_text: None,
                expected_remaining_percent: Some(60.0),
                account_index: None,
                error: None,
                captured_at: None,
                windows: Vec::new(),
                reset_cards: None,
            }],
            hidden_ring_count: 0,
            overflow_urgent: false,
            dragging_block_id: None,
            block_drop_guide_x: None,
            dragging_window: false,
            router_enabled: true,
            router_state: "queued".into(),
            router_attention: false,
            router_queued: 12,
            show_system: true,
            cpu_pct: Some(25.0),
            mem_pct: Some(60.0),
            disk_pct: Some(5.0),
            gpu_pct: Some(15.0),
            net_pct: Some(10.0),
            tok_per_sec: Some(88.5),
            hovered_zone: None,
            pressed_zone: None,
        }
    }

    #[test]
    fn expanded_dock_exposes_move_handle_blocks_and_drop_targets() {
        let layout = DockLayout::compute(&sample_model(false), 40.0);
        assert!(layout.collapse_rect.is_none(), "expanded dock must not draw left arrow");
        let (gl, gr) = layout.move_handle_rect.expect("left move grip present");
        assert_eq!(layout.hit_test((gl + gr) / 2.0, 20.0), DockHitZone::MoveHandle);
        assert_eq!(layout.block_at((gl + gr) / 2.0, 20.0), None, "move handle must not belong to a module block");
        assert_eq!(layout.hit_test(40.0, 1.0), DockHitZone::Background, "top frame margin drags whole bar");

        let acct_blk = layout.blocks.iter().find(|b| b.id == "accounts").unwrap();
        assert_eq!(layout.hit_test(acct_blk.left + 12.0, 20.0), DockHitZone::Ring(0));
        assert_eq!(layout.block_at(acct_blk.left + 12.0, 20.0), Some("accounts"));
        let (ol, or) = layout.overflow_rect.expect("overflow chip present");
        assert_eq!(layout.hit_test((ol + or) / 2.0, 20.0), DockHitZone::Overflow);
        assert_eq!(layout.block_at((ol + or) / 2.0, 20.0), Some("accounts"));

        let router_blk = layout.blocks.iter().find(|b| b.id == "router").unwrap();
        assert!((router_blk.right - router_blk.left - 28.0).abs() < 0.01);
        assert_eq!(layout.hit_test((router_blk.left + router_blk.right) / 2.0, 20.0), DockHitZone::Router);
        let sys_blk = layout.blocks.iter().find(|b| b.id == "system").unwrap();
        assert!((sys_blk.right - sys_blk.left - 44.0).abs() < 0.01);
        let rate_blk = layout.blocks.iter().find(|b| b.id == "rate").unwrap();
        assert!((rate_blk.right - rate_blk.left - 44.0).abs() < 0.01);
        assert_eq!(layout.hit_test((rate_blk.left + rate_blk.right) / 2.0, 20.0), DockHitZone::Rate);

        // Dragging "rate" before "accounts" resolves insertion before "accounts"
        let drop_first = layout
            .find_block_drop("rate", acct_blk.left + 4.0, 20.0, 40.0)
            .expect("drop before accounts");
        assert_eq!(drop_first.before_id.as_deref(), Some("accounts"));
        // Dropping "rate" back at its current end slot is a no-op
        assert!(layout.find_block_drop("rate", rate_blk.left + 10.0, 20.0, 40.0).is_none());
        // Dragging outside the dock cancels the move
        assert!(layout.find_block_drop("rate", acct_blk.left + 4.0, -5.0, 40.0).is_none());
        // Dragging "accounts" past "rate" moves it to the end (before_id = None)
        let drop_end = layout
            .find_block_drop("accounts", rate_blk.right - 2.0, 20.0, 40.0)
            .expect("drop at end");
        assert_eq!(drop_end.before_id, None);
    }

    #[test]
    fn collapsed_dock_exposes_expand_chevron() {
        let layout = DockLayout::compute(&sample_model(true), 40.0);
        let (tl, tr) = layout.collapse_rect.expect("collapsed dock needs expand chevron");
        assert_eq!(layout.hit_test((tl + tr) / 2.0, 20.0), DockHitZone::CollapseToggle);
    }

    #[test]
    fn native_hover_previews_use_one_unified_size_across_all_views() {
        let model = sample_model(false);
        let unified = PreviewRenderer::unified_logical_size();
        assert_eq!(PreviewRenderer::logical_size(&model.visible_rings[0]), unified);
        assert_eq!(PreviewRenderer::logical_size_system(), unified);
        assert_eq!(PreviewRenderer::logical_size_rate(&LiveOutputRate::default()), unified);
        assert_eq!(PreviewRenderer::logical_size_router(&RouterOverview::default()), unified);
    }
}
