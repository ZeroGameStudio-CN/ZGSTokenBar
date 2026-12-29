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
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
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
mod preview;
pub(crate) use preview::{PreviewCard, PreviewState, PreviewTarget};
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
                if model.area_layouts.get(block).is_some_and(|v| v.0) {
                    continue;
                }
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
            let (folded, width) = model.area_layouts.get(block).copied().unwrap_or_default();
            if folded {
                continue;
            }
            let width = width.unwrap_or_default() as f32;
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
                        let chip_w = if model.show_collapse_overflow && model.hidden_ring_count > 0
                        {
                            28.0
                        } else {
                            22.0
                        };
                        let cr = cl + chip_w;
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
                    let rr = x + if width > 0.0 { width } else { 28.0 };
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
                    let sr = x + width.max(44.0);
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
                    let rr = x + width.max(44.0);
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
        let had_rt = self.rt.is_some();
        if self.paint_once(hwnd, dpi, model) {
            return true;
        }
        // Recover immediately on first-frame D2DERR_RECREATE_TARGET after RDP/display switch
        if had_rt && self.rt.is_none() {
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

            let Some(rt) = self.rt.as_ref() else {
                let _ = ReleaseDC(None, screen_dc);
                return false;
            };
            let cy = lh / 2.0;

            let Ok(solid) = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None) else {
                let _ = rt.EndDraw(None, None);
                let _ = ReleaseDC(None, screen_dc);
                self.rt = None;
                self.icons.clear();
                self.last_frame_sig = 0;
                return false;
            };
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
            } else {
                solid.SetColor(&bg_bot);
                rt.FillRoundedRectangle(&pill, &solid);
            }
            solid.SetColor(&border_col);
            rt.DrawRoundedRectangle(&pill, &solid, 1.0, None);
            // Subtle top inner glass specular highlight
            solid.SetColor(&rgba(255, 255, 255, 0.08));
            rt.DrawLine(
                Vector2 { X: 10.0, Y: 1.8 },
                Vector2 { X: lw - 10.0, Y: 1.8 },
                &solid,
                0.8,
                None,
            );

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
                    solid.SetColor(&rgba(255, 255, 255, alpha));
                    rt.FillRoundedRectangle(&hr, &solid);
                    solid.SetColor(&rgba(255, 255, 255, alpha * 1.35));
                    rt.DrawRoundedRectangle(&hr, &solid, 0.75, None);
                }
            };

            // Subtle whole-bar drag grip (2x3 dots on left edge — separated from module reordering)
            if let Some((gl, gr)) = layout.move_handle_rect {
                let grip_active = model.dragging_window
                    || model.hovered_zone == Some(DockHitZone::MoveHandle);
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
                    solid.SetColor(&rgba(148, 184, 255, fill_a));
                    rt.FillRoundedRectangle(&gpill, &solid);
                }
                let dot_col = if model.dragging_window {
                    rgba(148, 184, 255, 0.92)
                } else if model.hovered_zone == Some(DockHitZone::MoveHandle) {
                    rgba(226, 232, 240, 0.68)
                } else {
                    rgba(203, 213, 225, 0.28)
                };
                solid.SetColor(&dot_col);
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
                            &solid,
                        );
                    }
                }
                solid.SetColor(&rgba(255, 255, 255, 0.08));
                rt.DrawLine(
                    Vector2 { X: gr + 1.5, Y: 10.0 },
                    Vector2 {
                        X: gr + 1.5,
                        Y: lh - 10.0,
                    },
                    &solid,
                    0.75,
                    None,
                );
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
                solid.SetColor(&rgba(255, 255, 255, bg_alpha));
                rt.FillRoundedRectangle(&chip, &solid);
                let mx = (tog_l + tog_r) / 2.0;
                draw_vector_chevron(
                    rt,
                    &solid,
                    mx,
                    cy,
                    true,
                    rgba(241, 245, 249, 0.94),
                    &self.stroke_round,
                );
            }

            // Hairline block dividers
            solid.SetColor(&rgba(255, 255, 255, 0.12));
            for &dx in &layout.dividers {
                rt.DrawLine(
                    Vector2 { X: dx, Y: 8.5 },
                    Vector2 { X: dx, Y: lh - 8.5 },
                    &solid,
                    0.9,
                    None,
                );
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
                    solid.SetColor(&rgba(122, 162, 247, 0.18));
                    rt.FillRoundedRectangle(&drect, &solid);
                    solid.SetColor(&rgba(148, 184, 255, 0.68));
                    rt.DrawRoundedRectangle(&drect, &solid, 1.15, None);
                }
                match blk.id.as_str() {
                    "accounts" => {
                        for &(idx, rl, rr) in &layout.ring_rects {
                            if let Some(ring) = model.visible_rings.get(idx) {
                                let hovered = model.hovered_zone == Some(DockHitZone::Ring(idx));
                                let pressed = model.pressed_zone == Some(DockHitZone::Ring(idx));
                                self.draw_ring(rt, &solid, ring, rl, rr - rl, cy, hovered, pressed);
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
                            solid.SetColor(&fill_col);
                            rt.FillRoundedRectangle(&chip, &solid);
                            solid.SetColor(&edge_col);
                            rt.DrawRoundedRectangle(&chip, &solid, 0.8, None);
                            if model.hidden_ring_count > 0 {
                                let chip_str = if model.show_collapse_overflow {
                                    format!("‹+{}", model.hidden_ring_count)
                                } else {
                                    format!("+{}", model.hidden_ring_count)
                                };
                                let lbl: Vec<u16> = chip_str.encode_utf16().collect();
                                let txt_col = if urgent_chip {
                                    rgba(255, 214, 220, 0.98)
                                } else {
                                    rgba(244, 247, 252, 0.96)
                                };
                                solid.SetColor(&txt_col);
                                rt.DrawText(
                                    &lbl,
                                    &self.font_badge,
                                    &chip.rect,
                                    &solid,
                                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                                    DWRITE_MEASURING_MODE_NATURAL,
                                );
                            } else {
                                // Crisp D2D vector chevron (<) instead of ugly font glyph
                                let mx = (cl + cr) / 2.0;
                                draw_vector_chevron(
                                    rt,
                                    &solid,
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
                            &solid,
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
                                &solid,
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
                        let track_col = rgba(255, 255, 255, 0.16);
                        let lbl_col = rgba(176, 188, 206, 0.92);
                        let dim_col = rgba(148, 163, 184, 0.48);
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
                            solid.SetColor(&track_col);
                            rt.FillRoundedRectangle(&rail, &solid);
                            if let Some(v) = *val {
                                if v > 0.0 {
                                    let fh =
                                        (bar_h * (v as f32 / 100.0).clamp(0.0, 1.0)).max(bar_w);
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
                                    solid.SetColor(&load_color(v));
                                    rt.FillRoundedRectangle(&fill, &solid);
                                }
                            }
                            let wide: Vec<u16> = label.encode_utf16().collect();
                            solid.SetColor(if val.is_some() { &lbl_col } else { &dim_col });
                            rt.DrawText(
                                &wide,
                                &self.font_metric,
                                &D2D_RECT_F {
                                    left: col_x - 1.0,
                                    top: lbl_top,
                                    right: col_x + col_w + 1.0,
                                    bottom: lbl_bot,
                                },
                                &solid,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        }
                    }
                    "rate" => {
                        let rr = blk.right.min(lw - 4.0).max(blk.left + 38.0);
                        draw_zone_hl(blk.left, rr, DockHitZone::Rate);
                        let active = model.tok_per_sec.is_some_and(|v| v >= 0.05);
                        let rate_txt: Vec<u16> = format_dock_rate_text(model.tok_per_sec)
                            .encode_utf16()
                            .collect();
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
                            solid.SetColor(&rgba(122, 162, 247, 0.14));
                            rt.FillRoundedRectangle(&glow, &solid);
                            solid.SetColor(&rgba(148, 184, 255, 0.22));
                            rt.DrawRoundedRectangle(&glow, &solid, 0.7, None);
                        }
                        let rate_col = if active {
                            rgba(248, 250, 252, 1.0)
                        } else {
                            rgba(162, 174, 194, 0.76)
                        };
                        solid.SetColor(&rate_col);
                        rt.DrawText(
                            &rate_txt,
                            &self.font_rate,
                            &num_rect,
                            &solid,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                        // Crisp luminous sapphire live dot beside "tok/s"
                        let unit_top = cy + 2.0;
                        let unit_bot = lh - 4.0;
                        let unit_cy = (unit_top + unit_bot) / 2.0;
                        if active {
                            let dot_x = (blk.left + rr) / 2.0 - 15.5;
                            if dot_x >= blk.left + 2.5 {
                                solid.SetColor(&rgba(122, 162, 247, 0.96));
                                rt.FillEllipse(
                                    &D2D1_ELLIPSE {
                                        point: Vector2 {
                                            X: dot_x,
                                            Y: unit_cy + 0.3,
                                        },
                                        radiusX: 1.5,
                                        radiusY: 1.5,
                                    },
                                    &solid,
                                );
                            }
                        }
                        let unit: Vec<u16> = "tok/s".encode_utf16().collect();
                        solid.SetColor(&rgba(148, 163, 184, 0.88));
                        rt.DrawText(
                            &unit,
                            &self.font_unit,
                            &D2D_RECT_F {
                                left: blk.left + if active { 4.0 } else { 0.0 },
                                top: unit_top,
                                right: rr,
                                bottom: unit_bot,
                            },
                            &solid,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                    _ => {}
                }
            }

            // Crisp emerald vertical drop insertion guide when reordering a dock module block
            if let Some(gx) = model.block_drop_guide_x {
                let top_y = 5.5f32;
                let bot_y = lh - 5.5;
                solid.SetColor(&rgba(74, 222, 128, 0.28));
                rt.DrawLine(
                    Vector2 { X: gx, Y: top_y },
                    Vector2 { X: gx, Y: bot_y },
                    &solid,
                    5.0,
                    &self.stroke_round,
                );
                solid.SetColor(&rgba(74, 222, 128, 0.96));
                rt.DrawLine(
                    Vector2 { X: gx, Y: top_y },
                    Vector2 { X: gx, Y: bot_y },
                    &solid,
                    2.0,
                    &self.stroke_round,
                );
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: gx, Y: top_y },
                        radiusX: 2.1,
                        radiusY: 2.1,
                    },
                    &solid,
                );
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: gx, Y: bot_y },
                        radiusX: 2.1,
                        radiusY: 2.1,
                    },
                    &solid,
                );
            }

            let end_ok = rt.EndDraw(None, None).is_ok();
            let ok = if end_ok {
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
                let ulw_ok = UpdateLayeredWindow(
                    hwnd,
                    Some(screen_dc),
                    None,
                    Some(&sz),
                    Some(self.surface.mem_dc),
                    Some(&src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                )
                .is_ok();
                self.layout = layout;
                self.last_frame_sig = if ulw_ok { sig } else { 0 };
                ulw_ok
            } else {
                self.rt = None;
                self.icons.clear();
                self.last_frame_sig = 0;
                false
            };
            let _ = ReleaseDC(None, screen_dc);
            ok
        }
    }

    /// Dual concentric quota ring (outer = primary window, inner = secondary window)
    /// with semantic health-band colors (Emerald >30%, Gold 15-30%, Coral <=15%),
    /// circular provider watermark inside, hover accent halo, and sleek corner % pill chip.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_ring(
        &self,
        rt: &ID2D1DCRenderTarget,
        solid: &ID2D1SolidColorBrush,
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
                solid.SetColor(&halo_col);
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: r_cy },
                        radiusX: outer_rad + 2.4,
                        radiusY: outer_rad + 2.4,
                    },
                    solid,
                    2.0,
                    None,
                );
                let wash_alpha = if pressed { 0.16 } else { 0.09 };
                solid.SetColor(&rgba(255, 255, 255, wash_alpha));
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: r_cy },
                        radiusX: outer_rad + 1.5,
                        radiusY: outer_rad + 1.5,
                    },
                    solid,
                );
            }

            // Subtle champagne pace-warning halo when primary window depletes before reset
            if ring.pace_warning && !ring.has_error && !hovered {
                solid.SetColor(&rgba(230, 181, 102, 0.34));
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: r_cy },
                        radiusX: outer_rad + 2.3,
                        radiusY: outer_rad + 2.3,
                    },
                    solid,
                    1.0,
                    None,
                );
            }

            // Outer ring track
            let track_alpha = if hovered { 0.24 } else { 0.17 };
            solid.SetColor(&rgba(255, 255, 255, track_alpha));
            rt.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: r_cy },
                    radiusX: outer_rad,
                    radiusY: outer_rad,
                },
                solid,
                outer_stroke,
                None,
            );

            // Outer ring progress arc (luxury provider accent when healthy, Champagne <=30%, Soft Rose <=15%)
            if let Some(rem) = ring.remaining_percent {
                let frac = (rem / 100.0).clamp(0.0, 1.0) as f32;
                let col = ring_color(&ring.provider, Some(rem), false);
                solid.SetColor(&col);
                if frac >= 0.995 {
                    rt.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: cx, Y: r_cy },
                            radiusX: outer_rad,
                            radiusY: outer_rad,
                        },
                        solid,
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
                        solid,
                        &self.stroke_round,
                    );
                }
            } else if ring.balance_text.is_some() {
                // Balance-only provider ring (DeepSeek / xAI / OpenRouter): crisp full provider accent halo
                let col = ring_color(&ring.provider, Some(100.0), false);
                solid.SetColor(&col);
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: r_cy },
                        radiusX: outer_rad,
                        radiusY: outer_rad,
                    },
                    solid,
                    outer_stroke,
                    None,
                );
            }

            // Inner concentric ring (secondary quota window — e.g. 5h inside 7d; red if weekly-blocked!)
            let has_inner = ring.secondary_remaining_percent.is_some() || ring.weekly_blocked;
            if let Some(sec) = ring.secondary_remaining_percent {
                let inner_stroke = 1.5f32;
                let inner_rad = outer_rad - (outer_stroke * 0.5 + inner_stroke * 0.5 + 1.35);
                if inner_rad > 3.5 {
                    solid.SetColor(&rgba(255, 255, 255, 0.13));
                    rt.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: cx, Y: r_cy },
                            radiusX: inner_rad,
                            radiusY: inner_rad,
                        },
                        solid,
                        inner_stroke,
                        None,
                    );
                    let s_frac = (sec / 100.0).clamp(0.0, 1.0) as f32;
                    let mut scol = if ring.weekly_blocked {
                        rgba(236, 107, 126, 0.96)
                    } else {
                        ring_color(&ring.provider, Some(sec), true)
                    };
                    scol.a = 0.92;
                    solid.SetColor(&scol);
                    if s_frac >= 0.995 {
                        rt.DrawEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2 { X: cx, Y: r_cy },
                                radiusX: inner_rad,
                                radiusY: inner_rad,
                            },
                            solid,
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
                            solid,
                            &self.stroke_round,
                        );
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
                    solid.SetColor(&rgba(248, 250, 252, 0.86));
                    rt.DrawLine(p0, p1, solid, 1.35, &self.stroke_round);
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

            // Official reset-forecast beacon at top-left corner when provider has an active/fresh notice
            if let Some(badge) = ring.forecast_badge {
                let bx = left + 4.4;
                let by = r_cy - outer_rad + 2.6;
                let (glow, core) = match badge {
                    "imminent" => (rgba(246, 189, 86, 0.34), rgba(246, 189, 86, 1.0)),
                    "banked" => (rgba(56, 217, 212, 0.34), rgba(56, 217, 212, 1.0)),
                    _ => (rgba(76, 195, 168, 0.34), rgba(76, 195, 168, 1.0)),
                };
                solid.SetColor(&glow);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: bx, Y: by },
                        radiusX: 4.6,
                        radiusY: 4.6,
                    },
                    solid,
                );
                solid.SetColor(&rgba(10, 12, 18, 0.88));
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: bx, Y: by },
                        radiusX: 3.3,
                        radiusY: 3.3,
                    },
                    solid,
                );
                solid.SetColor(&core);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: bx, Y: by },
                        radiusX: 2.35,
                        radiusY: 2.35,
                    },
                    solid,
                );
            }

            // Sleek bottom-left corner % (or compact balance) pill chip
            let (chip_txt, critical) = match ring.remaining_percent {
                Some(rem) => (format!("{:.0}%", rem), rem <= 15.0 || ring.weekly_blocked),
                None => match ring.balance_text.as_deref() {
                    Some(bal) => (compact_balance_chip(bal), false),
                    None => ("—".to_string(), ring.has_error),
                },
            };
            self.draw_corner_chip(rt, solid, left + 0.5, cy + 16.0, &chip_txt, critical, hovered);

            // Compact top-right multi-account index badge (1, 2, ...) when sibling accounts share a provider
            if let Some(idx_num) = ring.account_index.filter(|&n| n > 0) {
                let idx_txt = idx_num.to_string();
                let w = ((idx_txt.chars().count().max(1) as f32) * 4.8 + 5.5).clamp(11.5, 27.0);
                self.draw_corner_chip(
                    rt,
                    solid,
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
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_corner_chip(
        &self,
        rt: &ID2D1DCRenderTarget,
        solid: &ID2D1SolidColorBrush,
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
            solid.SetColor(&rgba(10, 12, 18, 0.82));
            rt.FillRoundedRectangle(&pill, solid);
            let edge_col = if critical {
                rgba(236, 107, 126, 0.78)
            } else {
                rgba(255, 255, 255, if hovered { 0.42 } else { 0.24 })
            };
            solid.SetColor(&edge_col);
            rt.DrawRoundedRectangle(&pill, solid, 0.75, None);
            let txt_col = if critical {
                rgba(244, 132, 148, 1.0)
            } else {
                rgba(244, 247, 252, 0.96)
            };
            let wide: Vec<u16> = text.encode_utf16().collect();
            solid.SetColor(&txt_col);
            rt.DrawText(
                &wide,
                &self.font_chip,
                &D2D_RECT_F {
                    left: pill.rect.left,
                    top: pill.rect.top - 0.5,
                    right: pill.rect.right,
                    bottom: pill.rect.bottom + 0.5,
                },
                solid,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// Authentic 1-to-3 branching vector Router glyph (direct D2D port of legacy RouterCardRenderer).
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_router_glyph(
        &self,
        rt: &ID2D1DCRenderTarget,
        solid: &ID2D1SolidColorBrush,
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

            for (i, &target) in outs.iter().enumerate() {
                let is_active = i as i32 == active_idx;
                solid.SetColor(if is_active { &state_col } else { &stroke_col });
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
                        rt.DrawGeometry(&geo, solid, w, &self.stroke_round);
                    }
                }
            }

            // Three output nodes
            let out_r = (s * 0.09).max(1.4);
            for (i, &target) in outs.iter().enumerate() {
                solid.SetColor(if i as i32 == active_idx {
                    &state_col
                } else {
                    &stroke_col
                });
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: target,
                        radiusX: out_r,
                        radiusY: out_r,
                    },
                    solid,
                );
            }

            // Root node with subtle surface knockout ring
            let root_r = (s * 0.125).max(1.8);
            solid.SetColor(&surface_bg);
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: root,
                    radiusX: root_r + 1.0,
                    radiusY: root_r + 1.0,
                },
                solid,
            );
            if state == "unknown" {
                solid.SetColor(&stroke_col);
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: root,
                        radiusX: root_r,
                        radiusY: root_r,
                    },
                    solid,
                    stroke_w,
                    None,
                );
            } else {
                solid.SetColor(if dim { &stroke_col } else { &state_col });
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: root,
                        radiusX: root_r,
                        radiusY: root_r,
                    },
                    solid,
                );
            }

            // Upper-right red alert dot when any slot is dirty_blocked / offline / primary alert!
            if attention {
                let alert_pt = Vector2 {
                    X: left + s * 0.90,
                    Y: top + s * 0.10,
                };
                solid.SetColor(&surface_bg);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: alert_pt,
                        radiusX: 3.4,
                        radiusY: 3.4,
                    },
                    solid,
                );
                solid.SetColor(&rgba(236, 107, 126, 1.0));
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: alert_pt,
                        radiusX: 2.3,
                        radiusY: 2.3,
                    },
                    solid,
                );
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// NATIVE D2D HOVER PREVIEWS
// ═══════════════════════════════════════════════════════════════════════════

enum PresentOutcome {
    Ok,
    RetryableTargetLoss,
    Failed,
}

pub struct PreviewRenderer {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    text_cache: preview::TextCache,
    previous: Option<(u32, u32, u32, String, PreviewCard)>,
    recent: std::collections::VecDeque<(u64, CachedSurface)>,
    rt: Option<ID2D1DCRenderTarget>,
    surface: CachedSurface,
    icons: HashMap<&'static str, ID2D1Bitmap>,
    font_title: IDWriteTextFormat,
    font_hero: IDWriteTextFormat,
    font_number: IDWriteTextFormat,
    font_row: IDWriteTextFormat,
    font_row_r: IDWriteTextFormat,
    font_small: IDWriteTextFormat,
    font_detail: IDWriteTextFormat,
    last_sig: u64,
    last_pos: Option<(i32, i32)>,
}

impl PreviewRenderer {
    pub fn invalidate(&mut self) {
        self.previous = None;
        self.recent.clear();
        self.last_sig = 0;
        self.last_pos = None;
    }

    pub fn release_surface(&mut self) {
        self.text_cache = preview::TextCache::default();
        self.surface.release();
        self.invalidate();
    }

    pub fn reset_render_target(&mut self) {
        self.rt = None;
        self.icons.clear();
        self.release_surface();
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
                font_title: mk(16.5, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                font_hero: mk(35.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                font_number: mk(20.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                font_row: mk(13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                font_row_r: mk(13.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                font_small: mk(11.5, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                font_detail: mk(11.5, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                dwrite,
                text_cache: preview::TextCache::default(),
                previous: None,
                recent: Default::default(),
                last_sig: 0,
                last_pos: None,
            })
        }
    }

    pub const UNIFIED_LOGICAL_WIDTH: i32 = 640;
    pub const UNIFIED_LOGICAL_HEIGHT: i32 = 428;

    pub fn unified_logical_size() -> (i32, i32) {
        (Self::UNIFIED_LOGICAL_WIDTH, Self::UNIFIED_LOGICAL_HEIGHT)
    }

    fn ensure_render_target(&mut self, dpi: u32) -> bool {
        if self.rt.is_some() {
            return true;
        }
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_SOFTWARE,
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
            true
        } else {
            false
        }
    }

    /// Pre-warm D2D software target, decoded icon bitmaps, and DirectWrite font fallback
    /// strictly into a temporary offscreen DIB without calling `UpdateLayeredWindow` on `hwnd`,
    /// so the hidden preview window never carries a stale layered bitmap before first show.
    pub fn warm(&mut self, _hwnd: HWND) {
        if self.rt.is_some() {
            return;
        }
        let frame = PreviewCard::rate(
            &LiveOutputRate::default(),
            &UnifiedTokenSummary::default(),
            &[],
            &PreviewState::default(),
            &SystemMetricsSnapshot::default(),
            true,
        );
        let pw = Self::UNIFIED_LOGICAL_WIDTH as u32;
        let ph = Self::UNIFIED_LOGICAL_HEIGHT as u32;
        if !self.ensure_render_target(96) {
            return;
        }
        unsafe {
            let screen_dc = GetDC(None);
            if !screen_dc.is_invalid() {
                if self.surface.ensure(screen_dc, pw, ph) {
                    let _ = self.render_to_surface(pw, ph, "midnight", &frame, None);
                }
                let _ = ReleaseDC(None, screen_dc);
            }
        }
        self.surface.release();
        self.invalidate();
    }

    fn render_to_surface(
        &mut self,
        pw: u32,
        ph: u32,
        palette: &str,
        frame: &PreviewCard,
        dirty: Option<RECT>,
    ) -> PresentOutcome {
        let lw = Self::UNIFIED_LOGICAL_WIDTH as f32;
        let lh = Self::UNIFIED_LOGICAL_HEIGHT as f32;
        let scale = (pw as f32 / lw).min(ph as f32 / lh);
        let draw_dpi = 96.0 * scale;
        let full = RECT {
            left: 0,
            top: 0,
            right: pw as i32,
            bottom: ph as i32,
        };
        let bind_rc = dirty
            .map(|r| RECT {
                left: ((r.left as f32 * scale).floor() as i32).max(0),
                top: ((r.top as f32 * scale).floor() as i32).max(0),
                right: ((r.right as f32 * scale).ceil() as i32).min(pw as i32),
                bottom: ((r.bottom as f32 * scale).ceil() as i32).min(ph as i32),
            })
            .filter(|r| r.left < r.right && r.top < r.bottom)
            .unwrap_or(full);

        unsafe {
            let Some(rt) = self.rt.as_ref() else {
                return PresentOutcome::RetryableTargetLoss;
            };
            if rt.BindDC(self.surface.mem_dc, &bind_rc).is_err() {
                self.rt = None;
                self.icons.clear();
                self.surface.release();
                self.invalidate();
                return PresentOutcome::RetryableTargetLoss;
            }
            rt.SetDpi(draw_dpi, draw_dpi);
            rt.SetTransform(&windows_numerics::Matrix3x2::translation(
                -(bind_rc.left as f32) / scale,
                -(bind_rc.top as f32) / scale,
            ));
            rt.BeginDraw();
            rt.Clear(Some(&rgba(0, 0, 0, 0.0)));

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
            }
            if let Ok(bd) = rt.CreateSolidColorBrush(&border_col, None) {
                rt.DrawRoundedRectangle(&card, &bd, 1.0, None);
            }

            let mut cache = std::mem::take(&mut self.text_cache);
            frame.draw(self, rt, &mut cache, dirty);
            self.text_cache = cache;

            if rt.EndDraw(None, None).is_ok() {
                PresentOutcome::Ok
            } else {
                // Critical: `rt.Clear(0)` may have already wiped a dirty sub-rect of `surface.mem_dc`,
                // so drop `rt`, `surface`, and `previous` to guarantee a clean full repaint on retry.
                self.rt = None;
                self.icons.clear();
                self.surface.release();
                self.invalidate();
                PresentOutcome::RetryableTargetLoss
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn publish(
        &mut self,
        hwnd: HWND,
        screen_dc: HDC,
        dst: Option<POINT>,
        frame: &PreviewCard,
        sig: u64,
        dpi: u32,
        palette: &str,
    ) -> bool {
        let (pw, ph) = (self.surface.width, self.surface.height);
        unsafe {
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
            let ok = UpdateLayeredWindow(
                hwnd,
                Some(screen_dc),
                dst.as_ref().map(|p| p as *const POINT),
                Some(&sz),
                Some(self.surface.mem_dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_ok();
            if ok {
                self.last_sig = sig;
                self.last_pos = dst.map(|p| (p.x, p.y));
                self.previous = Some((pw, ph, dpi, palette.to_string(), frame.clone()));
            } else {
                self.invalidate();
            }
            ok
        }
    }

    #[cfg(test)]
    pub fn present(&mut self, hwnd: HWND, dpi: u32, palette: &str, frame: &PreviewCard) -> bool {
        let mut rc = RECT::default();
        unsafe {
            if GetClientRect(hwnd, &mut rc).is_err() {
                return false;
            }
        }
        let pw = (rc.right - rc.left).max(1) as u32;
        let ph = (rc.bottom - rc.top).max(1) as u32;
        self.present_with_retry(hwnd, None, pw, ph, dpi, palette, frame)
    }

    /// Atomically render and commit position, size, and premultiplied alpha surface via
    /// `UpdateLayeredWindow` (with 1x automatic D2D target-loss retry).
    pub fn present_at(
        &mut self,
        hwnd: HWND,
        rect: (i32, i32, i32, i32),
        dpi: u32,
        palette: &str,
        frame: &PreviewCard,
    ) -> bool {
        let (x, y, w, h) = rect;
        let pw = w.max(1) as u32;
        let ph = h.max(1) as u32;
        self.present_with_retry(hwnd, Some(POINT { x, y }), pw, ph, dpi, palette, frame)
    }

    #[allow(clippy::too_many_arguments)]
    fn present_with_retry(
        &mut self,
        hwnd: HWND,
        dst: Option<POINT>,
        pw: u32,
        ph: u32,
        dpi: u32,
        palette: &str,
        frame: &PreviewCard,
    ) -> bool {
        match self.present_once(hwnd, dst, pw, ph, dpi, palette, frame) {
            PresentOutcome::Ok => true,
            PresentOutcome::RetryableTargetLoss => {
                matches!(
                    self.present_once(hwnd, dst, pw, ph, dpi, palette, frame),
                    PresentOutcome::Ok
                )
            }
            PresentOutcome::Failed => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn present_once(
        &mut self,
        hwnd: HWND,
        dst: Option<POINT>,
        pw: u32,
        ph: u32,
        dpi: u32,
        palette: &str,
        frame: &PreviewCard,
    ) -> PresentOutcome {
        let sig = frame.signature(pw, ph, dpi, palette);
        let dst_pos = dst.map(|p| (p.x, p.y));
        if sig == self.last_sig
            && sig != 0
            && self.surface.width == pw
            && self.surface.height == ph
            && !self.surface.mem_dc.is_invalid()
        {
            if dst.is_none() || self.last_pos == dst_pos {
                return PresentOutcome::Ok;
            }
            unsafe {
                let screen_dc = GetDC(None);
                if screen_dc.is_invalid() {
                    return PresentOutcome::Failed;
                }
                let ok = self.publish(hwnd, screen_dc, dst, frame, sig, dpi, palette);
                let _ = ReleaseDC(None, screen_dc);
                return if ok {
                    PresentOutcome::Ok
                } else {
                    PresentOutcome::Failed
                };
            }
        }

        if !self.ensure_render_target(dpi) {
            return PresentOutcome::Failed;
        }

        let lw = Self::UNIFIED_LOGICAL_WIDTH as f32;
        let lh = Self::UNIFIED_LOGICAL_HEIGHT as f32;
        let scale = (pw as f32 / lw).min(ph as f32 / lh);
        // Align the bound DC origin on both grids. Fractional translations
        // otherwise change DirectWrite's glyph snapping at 125/150 percent.
        let dirty = self.previous.as_ref().and_then(|(w, h, d, p, old)| {
            if *w == pw && *h == ph && *d == dpi && p == palette && self.last_sig != 0 {
                frame
                    .damage(old)
                    .filter(|_| (scale * 8.).fract().abs() < 0.0001)
                    .map(|mut r| {
                        r.left = r.left.div_euclid(8) * 8;
                        r.top = r.top.div_euclid(8) * 8;
                        r
                    })
                    .filter(|r| (r.right - r.left) * (r.bottom - r.top) < 180_000)
            } else {
                None
            }
        });
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return PresentOutcome::Failed;
            }
            // Retain two recent full frames for back-and-forth switches. Rotate
            // the DIBs instead of copying pixels. They are dropped on hide.
            let same_size = self.surface.width == pw && self.surface.height == ph;
            if !same_size || u64::from(pw) * u64::from(ph) * 8 > 6 * 1024 * 1024 {
                self.recent.clear();
            } else if self.last_sig != 0 {
                if let Some(i) = self.recent.iter().position(|(key, _)| *key == sig) {
                    if let Some((_, mut cached)) = self.recent.remove(i) {
                        std::mem::swap(&mut self.surface, &mut cached);
                        self.recent.push_back((self.last_sig, cached));
                        let ok = self.publish(hwnd, screen_dc, dst, frame, sig, dpi, palette);
                        let _ = ReleaseDC(None, screen_dc);
                        return if ok {
                            PresentOutcome::Ok
                        } else {
                            PresentOutcome::Failed
                        };
                    }
                } else if dirty.is_none() {
                    let mut next = if self.recent.len() == 2 {
                        self.recent
                            .pop_front()
                            .map(|(_, s)| s)
                            .unwrap_or_default()
                    } else {
                        CachedSurface::default()
                    };
                    if next.ensure(screen_dc, pw, ph) {
                        std::mem::swap(&mut self.surface, &mut next);
                        self.recent.push_back((self.last_sig, next));
                        self.last_sig = 0;
                        self.last_pos = None;
                    }
                }
            }
            if !self.surface.ensure(screen_dc, pw, ph) {
                let _ = ReleaseDC(None, screen_dc);
                self.surface.release();
                self.invalidate();
                return PresentOutcome::Failed;
            }

            let outcome = match self.render_to_surface(pw, ph, palette, frame, dirty) {
                PresentOutcome::Ok => {
                    if self.publish(hwnd, screen_dc, dst, frame, sig, dpi, palette) {
                        PresentOutcome::Ok
                    } else {
                        PresentOutcome::Failed
                    }
                }
                other => other,
            };
            let _ = ReleaseDC(None, screen_dc);
            outcome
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
    model.area_layouts.hash(&mut h);
    model.hovered_zone.hash(&mut h);
    model.pressed_zone.hash(&mut h);
    model.hidden_ring_count.hash(&mut h);
    model.overflow_urgent.hash(&mut h);
    model.dragging_block_id.hash(&mut h);
    model.block_drop_guide_x.map(|v| (v * 2.0).round() as i32).hash(&mut h);
    model.dragging_window.hash(&mut h);
    model.router_enabled.hash(&mut h);
    model.router_state.hash(&mut h);
    model.router_attention.hash(&mut h);
    model.router_queued.hash(&mut h);
    model.show_system.hash(&mut h);
    model.cpu_pct.map(|v| v.round() as i32).hash(&mut h);
    model.mem_pct.map(|v| v.round() as i32).hash(&mut h);
    model.disk_pct.map(|v| v.round() as i32).hash(&mut h);
    model.gpu_pct.map(|v| v.round() as i32).hash(&mut h);
    model.net_pct.map(|v| v.round() as i32).hash(&mut h);
    model.tok_per_sec.is_some_and(|v| v >= 0.05).hash(&mut h);
    format_dock_rate_text(model.tok_per_sec).hash(&mut h);
    for r in &model.visible_rings {
        r.card_key.hash(&mut h);
        r.provider.hash(&mut h);
        r.accent.hash(&mut h);
        r.remaining_percent.map(|v| v.round() as i32).hash(&mut h);
        r.secondary_remaining_percent.map(|v| v.round() as i32).hash(&mut h);
        r.pace_warning.hash(&mut h);
        r.weekly_blocked.hash(&mut h);
        r.has_error.hash(&mut h);
        r.in_use.hash(&mut h);
        r.expected_remaining_percent.map(|v| v.round() as i32).hash(&mut h);
        r.account_index.hash(&mut h);
        r.balance_text.hash(&mut h);
        r.forecast_badge.hash(&mut h);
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
    solid: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    point_right: bool,
    color: D2D1_COLOR_F,
    stroke: &ID2D1StrokeStyle,
) {
    unsafe {
        solid.SetColor(&color);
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
        rt.DrawLine(top, tip, solid, 1.5, stroke);
        rt.DrawLine(tip, bot, solid, 1.5, stroke);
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

fn rate_sparkline_peak(rate: &LiveOutputRate) -> f64 {
    rate.sparkline_60s
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .fold(0.0f64, f64::max)
        .max(
            rate.total_tok_s
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0),
        )
}

fn format_rate_peak_label(actual_peak: f64, zh: bool) -> String {
    let v = if actual_peak.is_finite() && actual_peak > 0.0 {
        actual_peak
    } else {
        0.0
    };
    let v = zgs_core::rate::round_1dp(v);
    if zh {
        if v >= 100.0 || v == 0.0 {
            format!("60s 峰值 {:.0} tok/s", v)
        } else {
            format!("60s 峰值 {:.1} tok/s", v)
        }
    } else if v >= 100.0 || v == 0.0 {
        format!("60s peak {:.0} tok/s", v)
    } else {
        format!("60s peak {:.1} tok/s", v)
    }
}

fn format_dock_rate_text(tok_per_sec: Option<f64>) -> String {
    match tok_per_sec {
        Some(v) if v.is_finite() && v >= 100.0 => format!("{v:.0}"),
        Some(v) if v.is_finite() && v > 0.0 => format!("{:.1}", zgs_core::rate::round_1dp(v)),
        Some(_) => "0.0".into(),
        None => "—".into(),
    }
}

fn format_rate_hero_text(total_tok_s: Option<f64>) -> String {
    format!("{} tok/s", format_dock_rate_text(total_tok_s.or(Some(0.0))))
}

#[cfg(test)]
fn compute_rate_preview_sig(
    rate:&LiveOutputRate,tokens:&UnifiedTokenSummary,w:u32,h:u32,dpi:u32,palette:&str,zh:bool
) -> u64 {
    PreviewCard::rate(rate,tokens,&[],&PreviewState::default(),&SystemMetricsSnapshot::default(),zh).signature(w,h,dpi,palette)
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

    pub(super) fn sample_model(collapsed: bool) -> DockRenderModel {
        DockRenderModel {
            collapsed,
            show_collapse_overflow: true,
            palette: "midnight".into(),
            area_layouts: Default::default(),
            block_order: vec!["accounts".into(), "router".into(), "system".into(), "rate".into()],
            visible_rings: vec![DockRingItem {
                card_key: "agy.1".into(),
                provider: "antigravity".into(),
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
                forecast_badge: None,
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
        let (w, h) = PreviewRenderer::unified_logical_size();
        assert_eq!((w, h), (640, 428));
        for dpi in [96, 120, 144] {
            let (pw, ph) = (w * dpi / 96, h * dpi / 96);
            assert_eq!(PreviewState::logical_point(pw - 1, ph - 1, pw, ph), Some((w - 1, h - 1)));
            assert_eq!(PreviewState::logical_point(pw, ph - 1, pw, ph), None);
        }
    }

    #[test]
    fn rate_preview_sig_tracks_leftmost_sparkline_point_estimated_flag_and_zero_peak_label() {
        let tokens = UnifiedTokenSummary::default();
        let mut rate = LiveOutputRate::default();
        rate.sparkline_60s = vec![0.0; 60];

        // Idle peak label must display 0 tok/s, NEVER the Y-axis floor 10 tok/s!
        assert_eq!(rate_sparkline_peak(&rate), 0.0);
        assert_eq!(format_rate_peak_label(rate_sparkline_peak(&rate), true), "60s 峰值 0 tok/s");
        assert_eq!(format_rate_peak_label(rate_sparkline_peak(&rate), false), "60s peak 0 tok/s");

        let sig_idle = compute_rate_preview_sig(&rate, &tokens, 280, 220, 96, "midnight", true);

        // Changing ONLY the leftmost sparkline point (index 0) must change the preview cache signature!
        let mut rate_left = rate.clone();
        rate_left.sparkline_60s[0] = 15.0;
        let sig_left = compute_rate_preview_sig(&rate_left, &tokens, 280, 220, 96, "midnight", true);
        assert_ne!(sig_idle, sig_left, "leftmost sparkline mutation must invalidate preview cache");

        // Changing estimated_tok_s vs confirmed_tok_s on a provider while keeping window_tok_s equal must also invalidate!
        let mut rate_p1 = rate.clone();
        rate_p1.providers.push(zgs_core::rate::ProviderRateShare {
            provider_id: "codex".into(),
            display_name: "Codex".into(),
            window_tok_s: 50.0,
            confirmed_tok_s: 50.0,
            estimated_tok_s: 0.0,
            last_response_tok_s: Some(100.0),
            share_percent: 100.0,
            generating: 1,
            tools: 0,
            latest_at: None,
            sparkline_60s: vec![0.0; 60],
            active_models: vec![zgs_core::rate::ActiveModelCount {
                label: "Astra".into(),
                provider_id: "codex".into(),
                count: 1,
                generating: 1,
                tools: 0,
                pending: false,
            }],
        });
        let mut rate_am = rate_p1.clone();
        rate_am.active_models = vec![zgs_core::rate::ActiveModelCount {
            label: "Astra".into(),
            provider_id: "codex".into(),
            count: 2,
            generating: 2,
            tools: 0,
            pending: false,
        }];
        assert_ne!(
            compute_rate_preview_sig(&rate_p1, &tokens, 280, 220, 96, "midnight", true),
            compute_rate_preview_sig(&rate_am, &tokens, 280, 220, 96, "midnight", true),
            "active model overview change must invalidate preview cache"
        );
        let mut rate_p2 = rate_p1.clone();
        rate_p2.providers[0].confirmed_tok_s = 0.0;
        rate_p2.providers[0].estimated_tok_s = 50.0;
        let sig_p1 = compute_rate_preview_sig(&rate_p1, &tokens, 280, 220, 96, "midnight", true);
        let sig_p2 = compute_rate_preview_sig(&rate_p2, &tokens, 280, 220, 96, "midnight", true);
        assert_ne!(sig_p1, sig_p2, "switching provider row to pure estimated (≈ prefix) must invalidate preview cache");

        // Integer boundary at >=100 tok/s: 100.46 ("100 tok/s") vs 100.51 ("101 tok/s") MUST produce different signatures!
        let mut rate_100a = rate.clone();
        rate_100a.total_tok_s = Some(100.46);
        rate_100a.sparkline_60s[59] = 100.5;
        let mut rate_100b = rate_100a.clone();
        rate_100b.total_tok_s = Some(100.51);
        assert_eq!(format_rate_hero_text(rate_100a.total_tok_s), "100 tok/s");
        assert_eq!(format_rate_hero_text(rate_100b.total_tok_s), "101 tok/s");
        assert_ne!(
            compute_rate_preview_sig(&rate_100a, &tokens, 280, 220, 96, "midnight", true),
            compute_rate_preview_sig(&rate_100b, &tokens, 280, 220, 96, "midnight", true),
            "integer display boundary crossing at >=100 tok/s must invalidate preview cache"
        );

        // Provider LLM display threshold (0.09 -> "tok/s" vs 0.15 -> "(0 LLM)") must invalidate cache!
        let mut rate_llm_a = rate_p1.clone();
        rate_llm_a.providers[0].last_response_tok_s = Some(0.09);
        let mut rate_llm_b = rate_p1.clone();
        rate_llm_b.providers[0].last_response_tok_s = Some(0.15);
        assert_ne!(
            compute_rate_preview_sig(&rate_llm_a, &tokens, 280, 220, 96, "midnight", true),
            compute_rate_preview_sig(&rate_llm_b, &tokens, 280, 220, 96, "midnight", true),
            "provider LLM visibility threshold crossing must invalidate preview cache"
        );

        // Main dock frame signature must also invalidate across integer display boundary at >=100 tok/s!
        let mut dm_a = sample_model(false);
        dm_a.tok_per_sec = Some(100.46);
        let mut dm_b = sample_model(false);
        dm_b.tok_per_sec = Some(100.51);
        assert_eq!(format_dock_rate_text(dm_a.tok_per_sec), "100");
        assert_eq!(format_dock_rate_text(dm_b.tok_per_sec), "101");
        assert_ne!(
            compute_dock_frame_sig(&dm_a, 300, 40, 96),
            compute_dock_frame_sig(&dm_b, 300, 40, 96),
            "main dock integer boundary crossing at >=100 tok/s must invalidate frame cache"
        );

        // router_attention, weekly_blocked, and balance_text flips must also invalidate dock frame cache!
        let base_dm = sample_model(false);
        let base_sig = compute_dock_frame_sig(&base_dm, 300, 40, 96);

        let mut dm_attn = base_dm.clone();
        dm_attn.router_attention = !dm_attn.router_attention;
        assert_ne!(base_sig, compute_dock_frame_sig(&dm_attn, 300, 40, 96));

        let mut dm_wb = base_dm.clone();
        dm_wb.visible_rings[0].weekly_blocked = !dm_wb.visible_rings[0].weekly_blocked;
        assert_ne!(base_sig, compute_dock_frame_sig(&dm_wb, 300, 40, 96));

        let mut dm_bal = base_dm.clone();
        dm_bal.visible_rings[0].balance_text = Some("$42.50".into());
        assert_ne!(base_sig, compute_dock_frame_sig(&dm_bal, 300, 40, 96));
    }
}

#[cfg(test)]
mod preview_tests;
