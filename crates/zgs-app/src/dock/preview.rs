//! Cache invalidation and the Direct2D pass consume the same formatted frame.
use super::*;
use serde_json::Value;
use std::hash::{Hash, Hasher};
use zgs_core::providers::{
    QuotaCard, QuotaWindow,
    strategy::{CodexAccountAdvice, PaceInfo, active_pace, weekly_release_for},
};
use zgs_core::rate::{ActiveModelCount, ProviderRateShare, provider_display_name, round_1dp};
use zgs_core::scanner::ConversationTurn;

const WHITE: u32 = 0xf2f6ff;
const TEXT: u32 = 0xd3dded;
const DIM: u32 = 0x9dacc4;
const BLUE: u32 = 0x91b7ff;
const MINT: u32 = 0x61dfc3;
const GOLD: u32 = 0xf5c47c;
const ROSE: u32 = 0xff909e;
const LILAC: u32 = 0xb9a3ff;

fn accent(id: &str) -> u32 {
    match id {
        "codex" => MINT,
        "claude" => 0xf5a37c,
        "grok" => LILAC,
        _ => BLUE,
    }
}

fn ink(rgb: u32, alpha: u8) -> D2D1_COLOR_F {
    rgba((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, alpha as f32 / 255.0)
}

#[derive(Hash, Clone, Copy, PartialEq, Eq)]
enum Font {
    Title,
    Hero,
    Body,
    Right,
    Small,
    Detail,
    Number,
}
use Font::*;

/// DirectWrite layouts are device-independent. Keep a small working set per
/// font, keyed by the exact text and width so clipping and ellipsis stay correct.
#[derive(Default)]
pub(super) struct TextCache {
    entries: HashMap<(Font, i32), HashMap<String, IDWriteTextLayout>>,
    count: usize,
}

impl TextCache {
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw(
        &mut self,
        renderer: &PreviewRenderer,
        rt: &ID2D1DCRenderTarget,
        brush: &ID2D1SolidColorBrush,
        font: Font,
        text: &str,
        x: i32,
        y: i32,
        width: i32,
    ) {
        if text.is_empty() || width <= 0 {
            return;
        }
        let (fmt, half) = match font {
            Title => (&renderer.font_title, 13),
            Hero => (&renderer.font_hero, 23),
            Body => (&renderer.font_row, 11),
            Right => (&renderer.font_row_r, 11),
            Small => (&renderer.font_small, 10),
            Detail => (&renderer.font_detail, 10),
            Number => (&renderer.font_number, 15),
        };
        if self.count >= 384 {
            self.entries.clear();
            self.count = 0;
        }
        let group = self.entries.entry((font, width)).or_default();
        let layout = if let Some(layout) = group.get(text) {
            layout
        } else {
            let wide: Vec<_> = text.encode_utf16().collect();
            let Ok(layout) =
                (unsafe { renderer.dwrite.CreateTextLayout(&wide, fmt, width as f32, (half * 2) as f32) })
            else {
                return;
            };
            self.count += 1;
            group.entry(text.to_owned()).or_insert(layout)
        };
        unsafe {
            rt.DrawTextLayout(
                Vector2 { X: x as f32, Y: (y - half) as f32 },
                layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }
}

#[derive(Hash, Clone, PartialEq)]
enum Item {
    Text(Font, u32, i32, i32, i32, String),
    Tile(i32, i32, i32, i32, i32, u32, u8),
    Icon(i32, i32, i32, String),
    Chart(Vec<i32>, Option<usize>),
}

impl Item {
    fn bounds(&self) -> RECT {
        let (x, y, w, h) = match *self {
            Self::Text(face, _, x, y, w, _) => {
                let half = match face {
                    Hero => 23,
                    Number => 15,
                    Title => 13,
                    _ => 11,
                };
                (x, y - half, w, 2 * half)
            }
            Self::Tile(x, y, w, h, _, _, _) => (x, y, w, h),
            Self::Icon(x, y, size, _) => (x, y, size, size),
            Self::Chart(..) => (24, 175, 250, 52),
        };
        RECT { left: x - 2, top: y - 2, right: x + w + 2, bottom: y + h + 2 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreviewTarget {
    Rate,
    System,
    Router,
    Quota(String),
}

impl PreviewTarget {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Rate => "rate",
            Self::System => "system",
            Self::Router => "router",
            Self::Quota(_) => "quota",
        }
    }
}

/// The dock and the card share one transient selection. A quota selection
/// follows the account key even if the dock reorders its rings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PreviewState {
    pub target: Option<PreviewTarget>,
    pub pinned: bool,
    pub pointer: Option<(i32, i32)>,
    pub offset: usize,
    pub provider: Option<String>,
    pub offsets: std::collections::BTreeMap<Option<String>, usize>,
    pub sort: Option<usize>,
    pub wheel_delta: i32,
    pub drag: Option<i32>,
}

impl PreviewState {
    pub fn select(&mut self, target: PreviewTarget, click: bool) -> bool {
        if self.pinned && !click {
            return false;
        }
        let same = self.target.as_ref() == Some(&target);
        self.pinned = click && !(same && self.pinned);
        if !same {
            *self = Self { pinned: self.pinned, ..Default::default() };
        }
        self.target = Some(target);
        self.pointer = None;
        true
    }

    pub fn point(&mut self, point: Option<(i32, i32)>) -> bool {
        if self.target.is_none() || self.pointer == point {
            return false;
        }
        self.pointer = point;
        true
    }

    pub fn scope(&mut self, next: Option<String>) {
        if self.provider != next {
            self.offsets.insert(self.provider.take(), self.offset);
            self.offset = self.offsets.remove(&next).unwrap_or_default();
            self.provider = next;
            self.wheel_delta = 0;
        }
    }

    pub fn wheel(&mut self, delta: i16) -> isize {
        if self.wheel_delta * i32::from(delta) < 0 {
            self.wheel_delta = 0;
        }
        self.wheel_delta += i32::from(delta);
        let steps = self.wheel_delta / 120;
        self.wheel_delta %= 120;
        -(steps as isize)
    }

    pub fn scroll(&mut self, steps: isize, len: usize, capacity: usize) -> bool {
        if self.target.is_none() || capacity == 0 {
            return false;
        }
        let old = self.offset.min(len.saturating_sub(capacity));
        self.offset = old.saturating_add_signed(steps).min(len.saturating_sub(capacity));
        self.offset != old
    }

    pub fn hit(&self, x: i32, y: i32, w: i32, h: i32) -> bool {
        self.pointer.is_some_and(|(px, py)| (x..x + w).contains(&px) && (y..y + h).contains(&py))
    }

    pub fn over_close(&self) -> bool {
        self.hit(591, 9, 40, 38)
    }

    pub fn click_card(&mut self) {
        if self.over_close() {
            *self = Self::default();
        } else if self.target.is_some() {
            self.pinned = !self.pinned;
        }
    }

    pub fn logical_point(x: i32, y: i32, w: i32, h: i32) -> Option<(i32, i32)> {
        let (lw, lh) = PreviewRenderer::unified_logical_size();
        let scale = (w as f32 / lw as f32).min(h as f32 / lh as f32);
        if scale <= 0.0 || x < 0 || y < 0 || x >= w || y >= h {
            return None;
        }
        let pt = ((x as f32 / scale) as i32, (y as f32 / scale) as i32);
        (pt.0 < lw && pt.1 < lh).then_some(pt)
    }
}

#[derive(Hash, Clone)]
pub(crate) struct PreviewCard(Vec<Item>, &'static str, Viewport);

#[derive(Clone, Copy, Default, Hash, Debug)]
pub(crate) struct Viewport {
    pub first: usize,
    pub total: usize,
    pub capacity: usize,
    pub y: i32,
    pub h: i32,
    pub thumb: i32,
    pub top: i32,
}
impl Viewport {
    fn new(ui: &PreviewState, total: usize, capacity: usize, y: i32, h: i32) -> Self {
        let last = total.saturating_sub(capacity);
        let first = ui.offset.min(last);
        let thumb = ((h as usize * capacity / total.max(1)) as i32).clamp(18, h);
        let top = y + ((h - thumb) as usize * first / last.max(1)) as i32;
        Self { first, total, capacity, y, h, thumb, top }
    }
    pub fn max(self) -> usize {
        self.total.saturating_sub(self.capacity)
    }
    pub fn end(self) -> usize {
        (self.first + self.capacity).min(self.total)
    }
    pub fn range(self) -> String {
        format!("{}–{} / {}", self.first + 1, self.end(), self.total)
    }
    pub fn at(self, y: i32) -> usize {
        let len = (self.h - self.thumb).max(1) as usize;
        ((y - self.y).clamp(0, len as i32) as usize * self.max() + len / 2) / len
    }
}

impl PreviewCard {
    #[cfg(test)]
    pub fn contains_label(&self, label: &str) -> bool {
        self.0.iter().any(|item| matches!(item,Item::Text(_,_,_,_,_,s) if s==label))
    }
    #[cfg(test)]
    pub fn contains_text(&self, needle: &str) -> bool {
        self.0.iter().any(|item| matches!(item, Item::Text(_, _, _, _, _, s) if s.contains(needle)))
    }
    pub fn viewport(&self) -> Viewport {
        self.2
    }
    fn list(&mut self, ui: &PreviewState, total: usize, capacity: usize, y: i32, h: i32) -> usize {
        let v = Viewport::new(ui, total, capacity, y, h);
        self.2 = v;
        if v.max() > 0 {
            let hot = ui.drag.is_some() || ui.hit(618, y, 17, h);
            self.tile(624, y, 3, h, 1, WHITE, 28);
            self.tile(
                if hot { 622 } else { 624 },
                v.top,
                if hot { 6 } else { 3 },
                v.thumb,
                2,
                if hot { MINT } else { DIM },
                220,
            );
        }
        v.first
    }

    /// Both the old and new bounds matter when text moves or a highlight goes away.
    /// A changed item count or viewport conservatively repaints the full surface.
    pub(super) fn damage(&self, old: &Self) -> Option<RECT> {
        if old.0.len() != self.0.len() {
            return None;
        }
        let mut result: Option<RECT> = None;
        for (a, b) in old.0.iter().zip(&self.0).filter(|(a, b)| a != b) {
            for r in [a.bounds(), b.bounds()] {
                let total = result.get_or_insert(r);
                total.left = total.left.min(r.left);
                total.top = total.top.min(r.top);
                total.right = total.right.max(r.right);
                total.bottom = total.bottom.max(r.bottom);
            }
        }
        result
    }

    pub(super) fn signature(&self, w: u32, h: u32, dpi: u32, palette: &str) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (w, h, dpi, palette, self).hash(&mut hasher);
        hasher.finish()
    }

    fn text(&mut self, font: Font, color: u32, x: i32, y: i32, width: i32, text: impl Into<String>) {
        self.0.push(Item::Text(font, color, x, y, width, text.into()));
    }
    #[allow(clippy::too_many_arguments)]
    fn tile(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: u32, alpha: u8) {
        if w > 0 && h > 0 {
            self.0.push(Item::Tile(x, y, w, h, r, color, alpha));
        }
    }
    fn icon(&mut self, id: &str, x: i32, y: i32, size: i32) {
        self.0.push(Item::Icon(x, y, size, if id == "agy" { "antigravity" } else { id }.into()));
    }
    fn line(&mut self, x: i32, y: i32, width: i32) {
        self.tile(x, y, width, 1, 0, WHITE, 23);
    }
    fn bar(&mut self, x: i32, y: i32, w: i32, h: i32, value: Option<f64>, color: u32) {
        self.tile(x, y, w, h, h / 2, WHITE, 28);
        if let Some(v) = value.filter(|&v| v > 0.) {
            let len = ((v.min(100.) * w as f64 / 100.).round() as i32).max(2);
            self.tile(x, y, len, h, (h / 2).min(len / 2), color, 238);
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn shell(
        ui: &PreviewState,
        zh: bool,
        title: &str,
        subtitle: &str,
        status: &str,
        color: u32,
        footer: &str,
    ) -> Self {
        let mut c = Self(Vec::with_capacity(150), "overview", Viewport::default());
        c.tile(20, 20, 5, 17, 2, color, 255);
        c.text(Title, WHITE, 35, 28, 144, title);
        c.text(Small, DIM, 177, 29, 218, subtitle);
        c.tile(402, 15, 98, 26, 13, color, 22);
        c.tile(411, 25, 6, 6, 3, color, 255);
        c.text(Right, color, 419, 28, 70, status);
        let pin_hover = ui.hit(507, 10, 82, 36);
        let pin_color = if ui.pinned {
            MINT
        } else if pin_hover {
            WHITE
        } else {
            TEXT
        };
        c.tile(
            509,
            14,
            79,
            28,
            8,
            pin_color,
            if pin_hover {
                45
            } else if ui.pinned {
                28
            } else {
                14
            },
        );
        // Draw a pin with native primitives so the symbol is independent of font fallback.
        c.tile(521, 21, 10, 2, 1, pin_color, 255);
        c.tile(523, 23, 6, 6, 1, pin_color, 235);
        c.tile(520, 28, 12, 2, 1, pin_color, 255);
        c.tile(525, 30, 2, 6, 1, pin_color, 255);
        c.text(
            Body,
            pin_color,
            539,
            28,
            48,
            match (ui.pinned, zh) {
                (true, true) => "已固定",
                (false, true) => "固定",
                (true, false) => "Pinned",
                _ => "Pin",
            },
        );
        if ui.over_close() {
            c.tile(595, 14, 29, 28, 7, ROSE, 39);
        }
        c.text(Number, if ui.over_close() { ROSE } else { DIM }, 603, 26, 21, "×");
        c.line(20, 54, 600);
        c.line(20, 390, 600);
        c.text(Small, DIM, 22, 409, 380, footer);
        let action = match (ui.pinned, zh) {
            (true, true) => "已固定 · 点击外部关闭",
            (false, true) => "悬停看详情 · 单击固定",
            (true, false) => "Pinned · Click outside to close",
            _ => "Hover for details · Click to pin",
        };
        c.text(Detail, BLUE, 406, 409, 211, action);
        c
    }

    pub fn detail(&self) -> &'static str {
        self.1
    }

    fn inspect(&mut self, kind: &'static str, color: u32, detail: impl Into<String>) {
        self.1 = kind;
        self.0.retain(|item| !matches!(item, Item::Text(_, _, _, 409, _, _)));
        self.tile(21, 406, 6, 6, 3, color, 255);
        self.text(Small, TEXT, 35, 409, 581, detail);
    }

    fn highlight(&mut self, x: i32, y: i32, width: i32, height: i32, color: u32) {
        self.tile(x, y, width, height, 7, color, 23);
        self.tile(x, y + 5, 3, height - 10, 1, color, 255);
    }

    fn split(&mut self) {
        self.tile(304, 66, 325, 313, 12, WHITE, 8);
        self.tile(292, 80, 1, 281, 0, WHITE, 18);
    }

    pub(super) unsafe fn draw(
        &self,
        renderer: &PreviewRenderer,
        rt: &ID2D1DCRenderTarget,
        cache: &mut TextCache,
        dirty: Option<RECT>,
    ) {
        unsafe {
            let Ok(brush) = rt.CreateSolidColorBrush(&ink(WHITE, 255), None) else { return };
            for item in &self.0 {
                if let Some(clip) = dirty {
                    let r = item.bounds();
                    if r.right < clip.left || r.left > clip.right || r.bottom < clip.top || r.top > clip.bottom
                    {
                        continue;
                    }
                }
                match item {
                    Item::Text(face, color, x, y, w, s) => {
                        brush.SetColor(&ink(*color, 255));
                        cache.draw(renderer, rt, &brush, *face, s, *x, *y, *w);
                    }
                    Item::Tile(x, y, w, h, r, color, alpha) => {
                        brush.SetColor(&ink(*color, *alpha));
                        let rect = D2D_RECT_F {
                            left: *x as f32,
                            top: *y as f32,
                            right: (x + w) as f32,
                            bottom: (y + h) as f32,
                        };
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect, radiusX: *r as f32, radiusY: *r as f32 },
                            &brush,
                        );
                    }
                    Item::Icon(x, y, size, id) => {
                        if let Some(bmp) = renderer.icons.get(id.as_str()) {
                            let rect = D2D_RECT_F {
                                left: *x as f32,
                                top: *y as f32,
                                right: (x + size) as f32,
                                bottom: (y + size) as f32,
                            };
                            rt.DrawBitmap(bmp, Some(&rect), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                        }
                    }
                    Item::Chart(points, cursor) => {
                        let _ = draw_curve(&renderer.d2d, rt, points, *cursor);
                    }
                }
            }
        }
    }

    pub(crate) fn rate(
        rate: &LiveOutputRate,
        tokens: &UnifiedTokenSummary,
        turns: &[ConversationTurn],
        ui: &PreviewState,
        sys: &SystemMetricsSnapshot,
        zh: bool,
    ) -> Self {
        let visible: Vec<_> = rate
            .providers
            .iter()
            .filter(|p| p.window_tok_s > 0. || p.generating + p.tools > 0)
            .take(4)
            .collect();
        let selected = visible
            .iter()
            .enumerate()
            .find_map(|(i, p)| ui.hit(14, 257 + i as i32 * 30, 273, 30).then_some(*p))
            .or_else(|| visible.iter().copied().find(|p| Some(&p.provider_id) == ui.provider.as_ref()));
        let active = rate.total_tok_s.is_some_and(|v| v >= 0.05);
        let matches = |t: &&ConversationTurn| selected.is_none_or(|p| t.provider_id == p.provider_id);
        let count = selected.map_or(turns.len(), |_| turns.iter().filter(matches).count());
        let start = ui.offset.min(count.saturating_sub(4));
        let subtitle = if let Some(p) = selected {
            if count > 4 {
                format!("{}   {}–{} / {count}", p.display_name, start + 1, start + 4)
            } else if zh {
                format!("{}  ·  30 秒滑动均速", p.display_name)
            } else {
                format!("{}  ·  30s average", p.display_name)
            }
        } else {
            match (turns.len() > 4, zh) {
                (true, true) => {
                    format!("30 秒均速    ·    会话 {}–{} / {}    滚轮浏览", start + 1, start + 4, turns.len())
                }
                (true, false) => {
                    format!("30s avg   ·   Chats {}–{} / {}   Scroll", start + 1, start + 4, turns.len())
                }
                (false, true) => "30 秒滑动均速".into(),
                (false, false) => "30s moving average".into(),
            }
        };
        let mut c = Self::shell(
            ui,
            zh,
            if zh { "实时吞吐" } else { "Throughput" },
            &subtitle,
            &if zh {
                format!("活跃 {}", rate.active_session_count)
            } else {
                format!("{} active", rate.active_session_count)
            },
            if active { MINT } else { DIM },
            &network_summary(sys, zh),
        );
        c.split();

        let confirmed = selected.map_or(rate.measured_tok_s, |p| p.confirmed_tok_s);
        let estimate = selected.map_or(rate.estimated_tok_s, |p| p.estimated_tok_s);
        let total = selected.map(|p| p.window_tok_s).or(rate.total_tok_s);
        let series = selected.map_or(&rate.sparkline_60s, |p| &p.sparkline_60s);
        let peak = selected.map_or_else(
            || rate_sparkline_peak(rate),
            |p| series.iter().copied().fold(p.window_tok_s, f64::max),
        );
        let models: &[ActiveModelCount] = selected.map_or(&rate.active_models, |p| &p.active_models);
        let models_hovered = selected.is_none() && ui.hit(14, 123, 272, 26);
        if let Some(p) = selected {
            c.icon(&p.provider_id, 246, 71, 25);
            c.inspect("provider", accent(&p.provider_id), if zh {
                format!("{}   ·   占全局 {:.1}%     生成中 {}     工具中 {}     已确认 {:.1}     在途 ≈{:.1}",
                    p.display_name,p.share_percent,p.generating,p.tools,round_1dp(confirmed),round_1dp(estimate))
            } else {
                format!("{}   ·   {:.1}% of total     Generating {}     Tools {}     Recorded {:.1}     Est. {:.1}",
                    p.display_name,p.share_percent,p.generating,p.tools,round_1dp(confirmed),round_1dp(estimate))
            });
        } else if models_hovered {
            let top_col = models
                .first()
                .map(|m| if m.pending { DIM } else { accent(&m.provider_id) })
                .unwrap_or(DIM);
            c.highlight(14, 124, 273, 24, top_col);
            c.inspect("models", top_col, format_active_models_inspect(models, &rate.providers, zh));
        } else if ui.hit(14, 64, 272, 58) {
            c.inspect(
                "throughput",
                MINT,
                if zh {
                    "近 30 秒的已确认输出 ＋ 尚未落盘的生成估算。工具等待期间不估算。"
                } else {
                    "30s recorded output plus in-flight generation. Tool waits add no estimate."
                },
            );
        }
        let hero = format_rate_hero_text(total);

        let (number, unit) = hero.split_once(' ').unwrap_or((&hero, ""));
        c.text(Hero, WHITE, 21, 83, 177, number);
        let unit_x = (number.len() as i32 * 20 + 30 - if number.contains('.') { 10 } else { 0 }).min(202);
        c.text(Body, DIM, unit_x, 90, 65, unit);
        c.text(
            Small,
            MINT,
            22,
            112,
            124,
            format!("{} {:.1}", if zh { "已确认" } else { "Recorded" }, round_1dp(confirmed)),
        );
        c.text(
            Detail,
            BLUE,
            146,
            112,
            131,
            format!("{} ≈{:.1}", if zh { "在途" } else { "Live" }, round_1dp(estimate)),
        );
        render_active_model_pills(&mut c, models, selected.map(|p| p.display_name.as_str()), zh);
        c.tile(21, 154, 257, 75, 9, BLUE, 13);
        let cursor = ui.pointer.filter(|_| ui.hit(21, 154, 257, 75) && series.len() >= 2).map(|(x, _)| {
            (((x - 31).clamp(0, 235) as f64 / 235.) * (series.len() - 1) as f64).round() as usize
        });
        if let Some(i) = cursor {
            let age = series.len() - 1 - i;
            let ts = rate.captured_at - chrono::Duration::seconds(age as i64);
            let stamp = ts.with_timezone(&Local).format("%H:%M:%S");
            let v = round_1dp(series[i]);
            c.text(Body, MINT, 31, 167, 140, format!("{v:.1} tok/s"));
            c.text(Detail, WHITE, 180, 167, 85, stamp.to_string());
            c.inspect(
                "history",
                MINT,
                if zh {
                    format!("近 60 秒   ·   每秒采样    峰值 {:.1} tok/s", round_1dp(peak))
                } else {
                    format!("Last 60s   ·   1s samples    Peak {:.1} tok/s", round_1dp(peak))
                },
            );
        } else {
            c.text(Small, DIM, 31, 167, 166, format_rate_peak_label(peak, zh));
            let last = selected.map_or(rate.latest_response_at, |p| p.latest_at);
            let age = last.map(|at| (rate.captured_at - at).num_seconds().max(0));
            c.text(
                Detail,
                DIM,
                198,
                167,
                69,
                age.map(|s| if zh { format!("{s}s 前") } else { format!("{s}s ago") })
                    .unwrap_or_else(|| "—".into()),
            );
        }
        c.0.push(Item::Chart(series.iter().map(|v| (round_1dp(*v) * 10.0).round() as i32).collect(), cursor));
        c.text(Body, TEXT, 22, 245, 94, if zh { "平台贡献" } else { "Providers" });
        c.text(Detail, DIM, 117, 245, 67, if zh { "占比" } else { "Share" });
        c.text(Detail, DIM, 185, 245, 55, "tok/s");
        c.text(Detail, DIM, 241, 245, 36, "LLM");
        if visible.is_empty() {
            c.text(Small, DIM, 22, 284, 254, if zh { "近 30 秒暂无输出" } else { "No output in the last 30s" });
        }
        for (i, p) in visible.into_iter().enumerate() {
            let y = 272 + i as i32 * 30;
            let col = accent(&p.provider_id);
            if ui.hit(14, y - 15, 273, 30) {
                c.highlight(14, y - 14, 273, 28, col);
            }
            c.icon(&p.provider_id, 22, y - 8, 16);
            c.text(Body, TEXT, 46, y, 62, &p.display_name);
            c.bar(109, y - 2, 39, 5, Some(p.share_percent), col);
            c.text(Detail, DIM, 148, y, 36, format!("{:.0}%", p.share_percent));
            let approx = if p.estimated_tok_s >= 0.05 && p.confirmed_tok_s < 0.05 { "≈" } else { "" };
            c.text(Right, col, 185, y, 55, format!("{approx}{:.1}", round_1dp(p.window_tok_s)));
            let llm = p
                .last_response_tok_s
                .filter(|&v| v > 0.1)
                .map(|v| format!("{v:.0}"))
                .unwrap_or_else(|| "—".into());
            c.text(Detail, DIM, 241, y, 36, llm);
        }
        let generating = selected.map_or(rate.generating_count, |p| p.generating);
        let tools = selected.map_or(rate.tools_count, |p| p.tools);
        let heading = selected
            .map(|p| format!("{} {}", p.display_name, if zh { "会话" } else { "chats" }))
            .unwrap_or_else(|| if zh { "活跃与近期会话".into() } else { "Recent chats".into() });
        c.text(Body, WHITE, 320, 80, 115, heading);
        c.text(
            Detail,
            DIM,
            438,
            80,
            178,
            if zh {
                format!("生成中 {generating}    工具中 {tools}")
            } else {
                format!("Generating {generating}   Tools {tools}")
            },
        );
        let start = c.list(ui, count, 4, 98, 172);
        let mut rows = turns.iter().filter(matches).skip(start).take(c.2.capacity).peekable();
        if rows.peek().is_none() {
            c.text(
                Small,
                DIM,
                320,
                157,
                292,
                if zh { "暂无会话，等待模型输出" } else { "Waiting for the first response" },
            );
        }
        let mut focused = None;
        for (i, t) in rows.enumerate() {
            let y = 110 + i as i32 * 43;
            let col = accent(&t.provider_id);
            if ui.hit(310, y - 12, 313, 43) {
                c.highlight(310, y - 11, 313, 41, col);
                focused = Some(t);
                let title = t.title.as_deref().or(t.project_name.as_deref()).unwrap_or(&t.instance_label);
                let elapsed = fmt_elapsed_short(t.elapsed_seconds);
                c.inspect("session", col, format!("{}   ·   {elapsed}    {title}", t.instance_label));
            }
            c.icon(&t.provider_id, 320, y - 5, 19);
            if let Some(n) = t.instance_remaining_percent {
                c.bar(319, y + 18, 21, 3, Some(n), quota_ink(Some(n), col));
            }
            let title = t.title.as_deref().or(t.project_name.as_deref()).unwrap_or(&t.instance_label);
            c.text(Body, WHITE, 348, y, 190, title);
            let phase = match t.phase.as_str() {
                "generating" => {
                    if zh {
                        "生成中"
                    } else {
                        "Active"
                    }
                }
                "tools" => {
                    if zh {
                        "工具中"
                    } else {
                        "Tools"
                    }
                }
                "completed" => {
                    if zh {
                        "完成"
                    } else {
                        "Done"
                    }
                }
                "interrupted" => {
                    if zh {
                        "中断"
                    } else {
                        "Stopped"
                    }
                }
                _ => {
                    if zh {
                        "空闲"
                    } else {
                        "Idle"
                    }
                }
            };
            let speed = if t.window_tok_s >= 0.05 {
                let sign = if t.estimated_tok_s >= 0.05 { "≈" } else { "" };
                format!("{sign}{:.1}", round_1dp(t.window_tok_s))
            } else {
                "—".into()
            };
            c.text(Right, col, 542, y, 74, speed);
            let model = t.model.as_deref().unwrap_or_else(|| provider_display_name(&t.provider_id));
            let effort =
                t.effort.as_deref().filter(|s| !s.is_empty()).map(|s| format!(" · {s}")).unwrap_or_default();
            let instance = t
                .instance_remaining_percent
                .map(|n| format!("{} {n:.0}% · ", t.instance_label))
                .unwrap_or_default();
            c.text(Small, DIM, 348, y + 17, 188, format!("{instance}{model}{effort}"));
            c.text(Detail, DIM, 537, y + 17, 79, phase);
        }
        c.line(320, 273, 296);
        if let Some(t) = focused {
            let speed =
                |v: Option<f64>| v.map(|n| format!("{:.1}", round_1dp(n))).unwrap_or_else(|| "—".into());
            let first = t.first_token_seconds.map(|n| format!("{n:.1}s")).unwrap_or_else(|| "—".into());
            let color = accent(&t.provider_id);
            c.text(Body, WHITE, 320, 294, 192, t.model.as_deref().unwrap_or(&t.instance_label));
            c.text(Detail, color, 511, 294, 105, t.effort.as_deref().unwrap_or(""));
            let labels = if zh {
                ["输入", "输出", "缓存命中", "首字", "模型 tok/s", "整轮 tok/s"]
            } else {
                ["Input", "Output", "Cache", "TTFT", "LLM tok/s", "Turn tok/s"]
            };
            let stats = [
                t.input_tokens.map(fmt_tokens_short).unwrap_or_else(|| "—".into()),
                fmt_tokens_short(t.output_tokens),
                percent(t.cache_hit_percent),
                first,
                speed(t.last_response_tok_s),
                speed(t.turn_avg_tok_s),
            ];
            for (index, (label, value)) in labels.into_iter().zip(stats).enumerate() {
                let x = 320 + index as i32 / 3 * 153;
                let y = 317 + index as i32 % 3 * 23;
                c.text(Small, DIM, x, y, 71, label);
                c.text(Right, TEXT, x + 70, y, 70, value);
            }
            return c;
        }

        c.text(Body, WHITE, 320, 294, 130, if zh { "用量活动 · 12 周" } else { "Activity · 12 weeks" });
        let cost = tokens
            .today_usd_estimate
            .map(|v| format!("   ≈${v:.2}{}", if tokens.today_cost_partial { "+" } else { "" }))
            .unwrap_or_default();
        let cache = tokens
            .period_totals
            .get("today")
            .and_then(|p| p.cache_hit_percent)
            .map(|p| format!("{} {p:.0}%", if zh { "缓存" } else { "Cache" }))
            .unwrap_or_default();
        c.text(Detail, DIM, 450, 294, 166, format!("{cache}{cost}"));
        if ui.hit(310, 282, 312, 24) {
            let fmt = |n: Option<f64>, partial: bool| {
                n.map(|n| format!("${n:.2}{}", if partial { "+" } else { "" })).unwrap_or_else(|| "—".into())
            };
            let yesterday = fmt(tokens.yesterday_usd_estimate, tokens.yesterday_cost_partial);
            let week = fmt(tokens.last_7d_usd_estimate, tokens.last_7d_cost_partial);
            let month = fmt(tokens.last_30d_usd_estimate, tokens.last_30d_cost_partial);
            c.inspect(
                "cost",
                MINT,
                if zh {
                    format!("预估费用    昨日 {yesterday}    近 7 天 {week}    近 30 天 {month}")
                } else {
                    format!("Estimates    Yesterday {yesterday}    7 days {week}    30 days {month}")
                },
            );
        }
        let days: Vec<_> = tokens.heatmap_84d.iter().rev().take(84).collect();
        let max = days.iter().map(|d| d.total).max().unwrap_or(1).max(1);
        let mut hovered_day = None;
        for i in 0..84 {
            let value = days.get(i).map_or(0, |d| d.total.max(0));
            let alpha = if value > 0 { 45 + (210.0 * (value as f64 / max as f64).sqrt()) as u8 } else { 20 };
            let j = 83 - i as i32;
            let (x, y) = (321 + j / 7 * 9, 316 + j % 7 * 8);
            if let Some(day) = days.get(i).filter(|_| ui.hit(x - 1, y - 1, 9, 8)) {
                c.tile(x - 1, y - 1, 9, 8, 2, WHITE, 255);
                hovered_day = Some(*day);
            }
            c.tile(x, y, 7, 6, 1, MINT, alpha);
        }
        if let Some(day) = hovered_day {
            let day_total = day.total.max(0);
            let mut providers: Vec<(&str, i64)> = day
                .by_provider
                .iter()
                .filter(|(_, n)| **n > 0)
                .map(|(id, n)| (id.as_str(), *n))
                .collect();
            providers.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

            // Merge hovered day total + per-provider breakdown directly into the activity
            // summary block beside the heatmap instead of burying it in small footer text.
            c.tile(436, 309, 186, 69, 8, MINT, 14);
            c.tile(436, 315, 2, 57, 1, MINT, 210);
            let short_date = day.date.get(5..).unwrap_or(&day.date);
            c.text(
                Body,
                WHITE,
                444,
                322,
                94,
                format!("{short_date} {}", if zh { "总计" } else { "Total" }),
            );
            c.text(Right, MINT, 538, 322, 78, fmt_tokens_short(day_total));
            c.tile(444, 335, 172, 1, 0, WHITE, 20);

            let avg_ratio = (tokens.day_average_84d > 0 && day_total > 0)
                .then(|| (day_total as f64 / tokens.day_average_84d as f64) * 100.0);

            if providers.is_empty() {
                if let Some(pct) = avg_ratio {
                    c.text(Small, DIM, 444, 355, 98, if zh { "较 12 周日均" } else { "vs 12w avg" });
                    c.text(Detail, TEXT, 542, 355, 74, format!("{pct:.0}%"));
                } else {
                    c.text(
                        Small,
                        DIM,
                        444,
                        355,
                        172,
                        if day_total > 0 {
                            format!("{} tok", fmt_grouped_int(day_total))
                        } else if zh {
                            "当日无用量记录".into()
                        } else {
                            "No usage recorded".into()
                        },
                    );
                }
            } else if providers.len() <= 2 {
                for (row, (id, n)) in providers.iter().enumerate() {
                    let y = 348 + row as i32 * 18;
                    c.tile(444, y - 2, 4, 4, 2, accent(id), 255);
                    c.text(Small, TEXT, 453, y, 85, provider_display_name(id));
                    c.text(Detail, WHITE, 538, y, 78, fmt_tokens_short(*n));
                }
                if providers.len() == 1
                    && let Some(pct) = avg_ratio
                {
                    c.text(Small, DIM, 444, 366, 94, if zh { "较 12 周日均" } else { "vs 12w avg" });
                    c.text(Detail, DIM, 538, 366, 78, format!("{pct:.0}%"));
                }
            } else {
                let overflow = providers.len() > 4;
                let direct_count = if overflow { 3 } else { providers.len() };
                for (idx, (id, n)) in providers.iter().take(direct_count).enumerate() {
                    let col_x = 443 + (idx as i32 % 2) * 90;
                    let row_y = 348 + (idx as i32 / 2) * 18;
                    c.tile(col_x, row_y - 2, 4, 4, 2, accent(id), 255);
                    c.text(Small, DIM, col_x + 6, row_y, 38, provider_display_name(id));
                    c.text(Detail, TEXT, col_x + 44, row_y, 40, fmt_tokens_short(*n));
                }
                if overflow {
                    let rest_cnt = providers.len() - 3;
                    let rest_sum: i64 = providers[3..].iter().map(|(_, n)| *n).sum();
                    let (col_x, row_y) = (443 + 90, 348 + 18);
                    c.tile(col_x, row_y - 2, 4, 4, 2, DIM, 255);
                    c.text(
                        Small,
                        DIM,
                        col_x + 6,
                        row_y,
                        38,
                        if zh { format!("+{rest_cnt}项") } else { format!("+{rest_cnt}") },
                    );
                    c.text(Detail, TEXT, col_x + 44, row_y, 40, fmt_tokens_short(rest_sum));
                }
            }

            let ratio_sfx = avg_ratio
                .map(|pct| {
                    if zh {
                        format!("  ·  占 12 周日均 {pct:.0}%")
                    } else {
                        format!("  ·  {pct:.0}% of 12w avg")
                    }
                })
                .unwrap_or_default();
            c.inspect(
                "day",
                MINT,
                if zh {
                    format!(
                        "{}  ·  总计 {} ({} tokens){ratio_sfx}",
                        day.date,
                        fmt_tokens_short(day_total),
                        fmt_grouped_int(day_total),
                    )
                } else {
                    format!(
                        "{}  ·  Total {} ({} tokens){ratio_sfx}",
                        day.date,
                        fmt_tokens_short(day_total),
                        fmt_grouped_int(day_total),
                    )
                },
            );
        } else {
            let labels = if zh { ["今日", "日均", "累计"] } else { ["Today", "Daily avg", "All time"] };
            for (i, (label, n)) in labels
                .into_iter()
                .zip([tokens.today_total, tokens.day_average_84d, tokens.all_time_total])
                .enumerate()
            {
                let y = 320 + i as i32 * 23;
                if ui.hit(439, y - 11, 182, 23) {
                    c.highlight(439, y - 10, 182, 21, MINT);
                    let avg = fmt_tokens_short(tokens.week_average_12w);
                    c.inspect(
                        "tokens",
                        MINT,
                        if zh {
                            format!(
                                "{label}    {} ({} tokens)     ·     近 12 周周均 {avg}",
                                fmt_tokens_short(n),
                                fmt_grouped_int(n),
                            )
                        } else {
                            format!(
                                "{label}    {} ({} tokens)     ·     12-week average {avg}",
                                fmt_tokens_short(n),
                                fmt_grouped_int(n),
                            )
                        },
                    );
                }
                c.text(Small, DIM, 448, y, 76, label);
                c.text(Right, if i == 0 { MINT } else { WHITE }, 525, y, 91, fmt_tokens_short(n));
            }
        }
        c
    }

    pub(crate) fn system(s: &SystemMetricsSnapshot, ui: &PreviewState, zh: bool) -> Self {
        let mut c = Self::shell(
            ui,
            zh,
            if zh { "本机性能" } else { "System" },
            &format!(
                "{} {}  ·  {} NIC",
                s.logical_cpus,
                if zh { "逻辑核心" } else { "logical cores" },
                s.net_interfaces
            ),
            if zh { "实时监控" } else { "Live" },
            MINT,
            &format!(
                "{}   {}",
                if zh { "采样时间" } else { "Sampled" },
                s.captured_at.with_timezone(&Local).format("%H:%M:%S")
            ),
        );
        c.split();
        let disk = format!("R {}   W {}", speed(s.disk_read_bps), speed(s.disk_write_bps));
        let ram = if s.memory_total_bytes > 0 {
            format!(
                "{}  /  {}",
                fmt_bytes_short(s.memory_used_bytes as f64),
                fmt_bytes_short(s.memory_total_bytes as f64)
            )
        } else {
            "—".into()
        };
        let gpu = format!(
            "{}  ·  {} {}",
            s.gpu_top_engine.as_deref().unwrap_or("GPU"),
            s.gpu_active_processes,
            if zh { "活跃进程" } else { "active processes" }
        );
        for (i, (label, pct, info, tint)) in [
            (
                "CPU",
                s.cpu_percent,
                format!("{} {}", s.logical_cpus, if zh { "个逻辑处理器" } else { "logical processors" }),
                BLUE,
            ),
            (if zh { "内存" } else { "Memory" }, s.memory_percent, ram, LILAC),
            (if zh { "磁盘" } else { "Disk" }, s.disk_percent, disk, GOLD),
            ("GPU", s.gpu_percent, gpu, MINT),
            (
                if zh { "网络" } else { "Network" },
                s.net_util_percent,
                format!("↓ {}   ↑ {}", speed(s.net_rx_bps), speed(s.net_tx_bps)),
                BLUE,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 81 + i as i32 * 64;
            let color = if pct.is_some_and(|p| p > 85.) { ROSE } else { tint };
            if ui.hit(14, y - 15, 272, 61) {
                c.highlight(14, y - 14, 272, 58, color);
                let load = pct.map(|v| format!("{v:.2}%")).unwrap_or_else(|| "—".into());
                c.inspect("metric", color, format!("{label}   {load}      ·      {info}"));
            }
            c.text(Body, WHITE, 22, y, 135, label);
            c.text(Right, color, 168, y, 109, percent(pct));
            c.bar(22, y + 14, 255, 5, pct, color);
            c.text(Small, DIM, 22, y + 33, 255, info);
        }
        let start = c.list(ui, s.top_processes.len(), 5, 99, 180);
        c.text(
            Body,
            WHITE,
            320,
            81,
            112,
            if c.2.max() > 0 {
                c.2.range()
            } else if zh {
                "进程".into()
            } else {
                "Processes".into()
            },
        );
        for (i, key) in ["CPU", if zh { "内存" } else { "RAM" }, "GPU"].iter().enumerate() {
            c.text(Detail, DIM, 435 + i as i32 * 62, 81, 56, *key);
        }
        if s.top_processes.is_empty() {
            c.text(
                Small,
                DIM,
                320,
                150,
                291,
                if zh { "正在采集进程数据" } else { "Collecting process samples" },
            );
        }
        let mut processes: Vec<_> = s.top_processes.iter().collect();
        for (index, (row, col, title)) in
            [(0, BLUE, "CPU"), (1, LILAC, if zh { "内存" } else { "RAM" }), (3, MINT, "GPU")]
                .into_iter()
                .enumerate()
        {
            let x = 432 + index as i32 * 62;
            if ui.sort.map_or_else(|| ui.hit(x, 69, 62, 26) || ui.hit(14, 66 + row * 64, 272, 61), |s| s == index) {
                processes.sort_by(|a, b| match index {
                    0 => b.cpu_percent.total_cmp(&a.cpu_percent),
                    1 => b.memory_bytes.cmp(&a.memory_bytes),
                    _ => b.gpu_percent.total_cmp(&a.gpu_percent),
                });
                c.tile(x, 94, 60, 2, 1, col, 220);
                if ui.hit(x, 69, 62, 26) {
                    c.inspect(
                        "sort",
                        col,
                        if zh {
                            format!("当前进程列表按 {title} 占用降序显示")
                        } else {
                            format!("Visible processes sorted by {title}")
                        },
                    );
                }
            }
        }
        for (i, p) in processes.into_iter().skip(start).take(c.2.capacity).enumerate() {
            let y = 116 + i as i32 * 36;
            if ui.hit(310, y - 17, 313, 36) {
                c.highlight(310, y - 16, 313, 32, BLUE);
                c.inspect(
                    "process",
                    BLUE,
                    format!(
                        "{}  ×{}    ·    CPU {:.1}%    ·    {}    ·    GPU {:.1}%",
                        p.name,
                        p.count,
                        p.cpu_percent,
                        fmt_bytes_short(p.memory_bytes as f64),
                        p.gpu_percent
                    ),
                );
            } else if i % 2 == 0 {
                c.tile(314, y - 15, 308, 30, 6, WHITE, 10);
            }
            let counts = if p.count > 1 { format!(" ×{}", p.count) } else { String::new() };
            c.text(Body, TEXT, 321, y, 111, format!("{}{counts}", p.name));
            c.text(Detail, BLUE, 432, y, 59, format!("{:.1}%", p.cpu_percent));
            c.text(Detail, TEXT, 493, y, 62, fmt_bytes_short(p.memory_bytes as f64));
            c.text(Detail, MINT, 560, y, 55, format!("{:.1}%", p.gpu_percent));
        }
        c.line(320, 289, 295);
        let since = s
            .net_since
            .map(|at| at.with_timezone(&Local).format("%m/%d %H:%M").to_string())
            .unwrap_or_else(|| "—".into());
        c.text(
            Small,
            DIM,
            320,
            310,
            186,
            if zh { format!("累计流量   {since} 起") } else { format!("Traffic since {since}") },
        );
        c.text(
            Right,
            WHITE,
            507,
            310,
            109,
            fmt_bytes_short(s.net_total_rx_bytes.saturating_add(s.net_total_tx_bytes) as f64),
        );
        for (i, (label, n, tint)) in [
            (if zh { "↓  下载" } else { "↓  Download" }, s.net_total_rx_bytes, MINT),
            (if zh { "↑  上传" } else { "↑  Upload" }, s.net_total_tx_bytes, BLUE),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 320 + i as i32 * 154;
            if ui.hit(x, 329, 142, 45) {
                c.highlight(x, 329, 142, 45, tint);
                c.inspect(
                    "network",
                    tint,
                    format!(
                        "{label}  ·  {since}    {n} bytes    ·    {}",
                        speed(if i == 0 { s.net_rx_bps } else { s.net_tx_bps })
                    ),
                );
            } else {
                c.tile(x, 329, 142, 45, 8, tint, 16);
            }
            c.text(Small, tint, x + 9, 351, 66, label);
            c.text(Right, WHITE, x + 72, 351, 61, fmt_bytes_short(n as f64));
        }
        c
    }

    #[cfg(test)]
    pub(crate) fn quota(
        card: &QuotaCard,
        primary: Option<&QuotaWindow>,
        in_use: bool,
        tokens: &UnifiedTokenSummary,
        advice: Option<&CodexAccountAdvice>,
        ui: &PreviewState,
        zh: bool,
    ) -> Self {
        Self::quota_with_forecast(card, primary, in_use, tokens, advice, None, ui, zh)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn quota_with_forecast(
        card: &QuotaCard,
        primary: Option<&QuotaWindow>,
        in_use: bool,
        tokens: &UnifiedTokenSummary,
        advice: Option<&CodexAccountAdvice>,
        forecast: Option<&zgs_core::reset_forecast::ProviderResetForecast>,
        ui: &PreviewState,
        zh: bool,
    ) -> Self {
        let now = Utc::now();
        let tint = accent(&card.provider);
        let expired = card.subscription_active_until.is_some_and(|end| end <= now);
        let blocked = primary
            .and_then(|w| active_pace(w, &card.windows, now))
            .is_some_and(|p| p.status == "weekly_blocked");
        let (state, ink) = if expired {
            (if zh { "已到期" } else { "Expired" }, ROSE)
        } else if card.error.is_some() {
            (if zh { "更新异常" } else { "Error" }, ROSE)
        } else if blocked {
            (if zh { "周限额" } else { "Weekly cap" }, GOLD)
        } else if in_use {
            (if zh { "使用中" } else { "In use" }, MINT)
        } else if card.active {
            (if zh { "当前账号" } else { "Current" }, tint)
        } else {
            (if zh { "备用" } else { "Standby" }, DIM)
        };
        let when = card.captured_at.map(|at| at.with_timezone(&Local).format("%m/%d %H:%M").to_string());
        let source = match card.source.as_str() {
            "cache" => {
                if zh {
                    "缓存"
                } else {
                    "Cached"
                }
            }
            "cockpit-snapshot" | "cockpit-cache" => "Cockpit",
            "api" => "API",
            _ => {
                if zh {
                    "更新"
                } else {
                    "Updated"
                }
            }
        };
        let stamp = when.map_or_else(
            || if zh { "等待读数".to_owned() } else { "No reading yet".into() },
            |at| format!("{source}  {at}"),
        );
        let notes = card
            .error
            .as_deref()
            .or_else(|| advice.map(|a| if zh { a.reason_zh.as_str() } else { a.reason_en.as_str() }))
            .unwrap_or(if zh {
                "悬停配额窗口查看用量与重置详情"
            } else {
                "Hover over a window for quota details"
            });
        let mut c =
            Self::shell(ui, zh, if zh { "订阅与额度" } else { "Subscription" }, &stamp, state, ink, notes);
        c.split();

        // Preserve the user's primary ring choice but expose every reported group.
        let count = card.windows.len();
        let fallback_avg_est = card
            .windows
            .iter()
            .find_map(|w| w.token_estimate.as_ref().filter(|e| resolve_calibrated_averages(e).is_some()));
        let multi_avg_band = count == 2 && fallback_avg_est.is_some();
        let offset = c.list(ui, count, 4, 99, 268);
        let rows = count.clamp(2, 4) as i32;
        let pitch = if multi_avg_band { 98 } else { 268 / rows };
        let selected = card
            .windows
            .iter()
            .skip(offset)
            .take(4)
            .enumerate()
            .find(|(i, _)| ui.hit(309, 99 + *i as i32 * pitch, 315, pitch))
            .map(|(_, w)| w);
        let shown = selected.or(primary).or_else(|| card.windows.first());
        let avg_est = shown
            .and_then(|w| w.token_estimate.as_ref())
            .filter(|e| resolve_calibrated_averages(e).is_some())
            .or(fallback_avg_est);
        let remaining = shown.and_then(QuotaWindow::remaining_percent);
        let color = if expired || blocked { ROSE } else { quota_ink(remaining, tint) };
        let (header_title, header_sub) = match card.account_hint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(hint) if hint.eq_ignore_ascii_case(card.label.trim()) => {
                (provider_card_title(&card.provider).to_owned(), hint.to_owned())
            }
            Some(hint) => (card.label.clone(), hint.to_owned()),
            None => (card.label.clone(), "—".to_owned()),
        };
        c.icon(&card.provider, 22, 73, 35);
        if let Some(raw_plan) = card.badge.as_deref().filter(|p| !p.trim().is_empty()) {
            let plan = compact_plan_badge(raw_plan);
            let badge_w = estimate_badge_width(&plan);
            let badge_x = 277 - badge_w;
            let title_w = (badge_x - 8 - 68).max(80);
            c.text(Title, WHITE, 68, 81, title_w, header_title);
            c.tile(badge_x, 69, badge_w, 24, 7, tint, 29);
            c.text(Right, tint, badge_x + 2, 81, badge_w - 10, plan);
        } else {
            c.text(Title, WHITE, 68, 81, 209, header_title);
        }
        c.text(Small, DIM, 68, 104, 209, header_sub);
        if ui.hit(14, 65, 271, 54) {
            let sampled = card
                .captured_at
                .map(|t| t.with_timezone(&Local).format("%Y/%m/%d %H:%M:%S").to_string())
                .unwrap_or_else(|| "—".into());
            c.inspect(
                "account",
                tint,
                format!(
                    "{}    {}    ·    {source}   {sampled}",
                    card.label,
                    card.badge.as_deref().unwrap_or("")
                ),
            );
        }

        // A reset is a quota boundary. Only an explicit subscription end date
        // can drive the "active until" label and the expired state.
        let plan_end = card.subscription_active_until;
        let billing = &card.benefits;
        let is_manual_sub = billing.subscription_source.as_deref() == Some("manual");
        let is_mail_sub = billing.subscription_source.as_deref() == Some("mail-sync");
        let is_date_only_sub = is_manual_sub || is_mail_sub;
        let is_auto_cycle = matches!(
            billing.subscription_renew_cycle.as_deref(),
            Some("monthly" | "yearly")
        ) && billing.subscription_will_renew != Some(false);
        let period = plan_end.or(billing.billing_end);
        let label = if plan_end.is_none() && billing.billing_end.is_some() {
            if zh { "计费周期" } else { "Billing cycle" }
        } else if plan_end.is_some() && is_auto_cycle && !expired {
            if zh { "订阅续费日" } else { "Renews on" }
        } else if zh {
            "订阅有效期"
        } else {
            "Valid until"
        };
        let period_text = if let Some(end) = period {
            format_subscription_period_text(
                end,
                now,
                billing.billing_start.filter(|_| plan_end.is_none()),
                is_date_only_sub,
                is_auto_cycle,
                zh,
            )
        } else if zh {
            "未提供".to_owned()
        } else {
            "Not reported".into()
        };
        c.text(Small, DIM, 22, 133, 80, label);
        c.text(Right, if expired { ROSE } else { WHITE }, 103, 133, 174, period_text);
        if ui.hit(14, 119, 272, 27) {
            c.highlight(14, 120, 272, 26, tint);
            let detail_tag = if is_mail_sub {
                match billing.subscription_renew_cycle.as_deref() {
                    Some("monthly") => if zh { " · 邮件按月" } else { " · mail monthly" },
                    Some("yearly") => if zh { " · 邮件按年" } else { " · mail yearly" },
                    _ => if zh { " · 邮件同步" } else { " · mail sync" },
                }
            } else if is_manual_sub {
                match billing.subscription_renew_cycle.as_deref() {
                    Some("monthly") => if zh { " · 手动按月" } else { " · manual monthly" },
                    Some("yearly") => if zh { " · 手动按年" } else { " · manual yearly" },
                    _ => if zh { " · 手动" } else { " · manual" },
                }
            } else if plan_end.is_some() {
                match billing.subscription_will_renew {
                    Some(false) => if zh { " · 不自动续费" } else { " · no auto-renew" },
                    Some(true) => if zh { " · 自动续费" } else { " · auto-renew" },
                    None => "",
                }
            } else {
                ""
            };
            let value = period
                .map(|end| {
                    let fmt = if is_date_only_sub { "%Y/%m/%d" } else { "%Y/%m/%d %H:%M %:z" };
                    format!("{}{detail_tag}", end.with_timezone(&Local).format(fmt))
                })
                .unwrap_or_else(|| {
                    if zh { "服务方没有返回日期".to_string() } else { "No provider date".into() }
                });
            c.inspect("subscription", tint, format!("{label}    {value}"));
        }

        c.tile(20, 155, 259, 121, 11, color, 17);
        let name = shown.map(|w| w.label.as_str()).unwrap_or(if zh { "可用余额" } else { "Balance" });
        c.text(Body, TEXT, 34, 175, 157, name);
        c.text(Detail, DIM, 193, 175, 72, if zh { "剩余" } else { "Remaining" });
        let amount = if shown.is_some_and(|w| w.unlimited) {
            "∞".to_string()
        } else if let Some(rem) = remaining {
            quota_percent(rem)
        } else {
            card.balance_text.clone().unwrap_or_else(|| "—".into())
        };
        c.text(if amount.len() <= 7 { Hero } else { Number }, color, 33, 208, 154, amount);
        if let Some(window) = shown {
            let limited = active_pace(window, &card.windows, now)
                .is_some_and(|p| p.status == "weekly_blocked");
            let release = if limited {
                weekly_release_for(&card.windows, Some(window), now)
            } else {
                window.resets_at
            };
            let (reset_val, reset_ink) = if release.is_some() {
                (fmt_reset_short(release, now, zh), if limited { GOLD } else { WHITE })
            } else if window.unlimited {
                (if zh { "不限".into() } else { "Unlimited".into() }, DIM)
            } else if window.used_percent.is_some_and(|u| u < 0.5) {
                (if zh { "待开启".into() } else { "Idle".into() }, DIM)
            } else {
                ("—".into(), DIM)
            };
            c.text(Right, reset_ink, 175, 205, 90, reset_val);
            if release.is_some_and(|at| at - now >= chrono::Duration::minutes(1)) {
                c.text(
                    Detail,
                    DIM,
                    167,
                    221,
                    98,
                    if limited {
                        if zh { "后解除周限" } else { "to unblock" }
                    } else if zh {
                        "后重置"
                    } else {
                        "to reset"
                    },
                );
            }
            c.bar(35, 237, 229, 6, remaining, color);
            let expected =
                window.resets_at.filter(|_| window.duration_seconds > 0 && !window.unlimited).map(|t| {
                    ((t - now).num_seconds() as f64 * 100.0 / window.duration_seconds as f64).clamp(0., 100.)
                });
            if let Some(p) = expected {
                c.tile(35 + (p * 2.28).round() as i32, 234, 2, 12, 1, WHITE, 234);
                c.text(
                    Detail,
                    DIM,
                    138,
                    259,
                    126,
                    if zh { format!("匀速应余 {p:.0}%") } else { format!("Pace {p:.0}%") },
                );
            }
            c.text(
                Small,
                TEXT,
                35,
                259,
                102,
                format!("{} {}", if zh { "已用" } else { "Used" }, percent(window.used_percent)),
            );
        }

        let mut fields = Vec::with_capacity(5);
        if let Some(ev) = forecast.and_then(|f| f.display_event()) {
            let is_pending = matches!(ev.signal.as_str(), "imminent" | "precursor");
            let f_label = if is_pending {
                if zh { "官方预告" } else { "Forecast" }
            } else if ev.signal == "banked" {
                if zh { "重置额度" } else { "Banked" }
            } else if zh {
                "官方重置"
            } else {
                "Official"
            };
            let f_val = if let Some(exp) = ev.expected_at {
                let exp_local = exp.with_timezone(&Local);
                let (tz_short, _) = zgs_core::reset_forecast::local_tz_labels(exp_local, zh);
                let local_str = exp_local.format("%m/%d %H:%M").to_string();
                if ev.is_expected_time_exact() {
                    if exp > now {
                        if zh {
                            if ev.deadline {
                                format!("{tz_short} {local_str}前")
                            } else {
                                format!("{tz_short} {local_str}")
                            }
                        } else if ev.deadline {
                            format!("By {local_str} {tz_short}")
                        } else {
                            format!("{local_str} {tz_short}")
                        }
                    } else if zh {
                        format!("{tz_short} {local_str} · 已到")
                    } else {
                        format!("{local_str} {tz_short} · Due")
                    }
                } else if exp > now {
                    if zh {
                        format!("约 {tz_short} {local_str}前")
                    } else {
                        format!("~By {local_str} {tz_short}")
                    }
                } else {
                    let day_str = exp_local.format("%m/%d").to_string();
                    if zh {
                        format!("约 {tz_short} {day_str} · 待确认")
                    } else {
                        format!("~{day_str} {tz_short} · Pending")
                    }
                }
            } else if is_pending {
                if let Some(eta) = ev.eta_text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if zh { format!("约 {eta}") } else { format!("~{eta}") }
                } else if zh {
                    "即将重置 · 未定时间".to_string()
                } else {
                    "Soon · Time TBD".to_string()
                }
            } else if let Some(ann) = ev.announced_at {
                let ann_local = ann.with_timezone(&Local);
                let (tz_short, _) = zgs_core::reset_forecast::local_tz_labels(ann_local, zh);
                let local_str = ann_local.format("%m/%d %H:%M").to_string();
                if zh {
                    format!("{tz_short} {local_str}")
                } else {
                    format!("{local_str} {tz_short}")
                }
            } else {
                zgs_core::reset_forecast::signal_label(&ev.signal, zh).to_string()
            };
            let f_col = if is_pending { GOLD } else { MINT };
            fields.push((f_label, f_val, f_col));
        }
        if card.provider == "codex" || (card.credits_balance.is_some() && card.balance_text.is_none()) {
            let credits = if billing.credits_unlimited {
                if zh { "不限".into() } else { "Unlimited".into() }
            } else if let Some(n) = card.credits_balance {
                format!("{n:.2}").trim_end_matches('0').trim_end_matches('.').to_owned()
            } else {
                match (billing.has_credits, zh) {
                    (Some(false), _) => "0".into(),
                    (Some(true), true) => "可用".into(),
                    (Some(true), false) => "Available".into(),
                    _ => "—".into(),
                }
            };
            fields.push((if zh { "积分余额" } else { "Credits" }, credits, WHITE));
        } else if let Some(balance) = card.balance_text.as_ref().filter(|_| shown.is_some()) {
            fields.push((if zh { "余额" } else { "Balance" }, balance.clone(), WHITE));
        }
        if let Some(cards) = &card.reset_cards {
            let n = cards.available_count;
            let expiry = cards
                .next_expiry
                .filter(|_| n > 0)
                .map(|t| {
                    let date = t.with_timezone(&Local).format("%m/%d");
                    if t <= now {
                        if zh { "  ·  待刷新".into() } else { "  ·  Refresh".into() }
                    } else if zh {
                        format!("  ·  {date} 到期")
                    } else {
                        format!("  ·  exp {date}")
                    }
                })
                .unwrap_or_default();
            let value = if zh { format!("{n} 张{expiry}") } else { format!("{n}{expiry}") };
            fields.push((if zh { "重置卡" } else { "Reset cards" }, value, if n > 0 { MINT } else { DIM }));
        }
        if let Some(priority) = advice.and_then(|a| a.priority) {
            fields.push((if zh { "使用优先级" } else { "Priority" }, format!("#{priority}"), tint));
        }
        let id = if card.provider == "antigravity" { "agy" } else { &card.provider };
        let platform_today = tokens
            .periods
            .get("today")
            .and_then(|rows| rows.iter().find(|row| row.provider_id == id || row.provider_id == card.provider))
            .map(|row| row.tokens);
        let acct_today = card.account_today_tokens_for(now);
        if let Some(acct_tokens) = acct_today {
            fields.push((
                if zh { "本账号今日" } else { "Account today" },
                format!("{} tok", fmt_tokens_short(acct_tokens)),
                MINT,
            ));
        } else if let Some(plat_tokens) = platform_today {
            fields.push((
                if zh { "本平台今日" } else { "Provider today" },
                format!("{} tok", fmt_tokens_short(plat_tokens)),
                TEXT,
            ));
        }
        if fields.len() < 3
            && card.windows.len() > 1
            && card.provider != "codex"
            && let Some((name, amount)) = card
                .windows
                .iter()
                .filter_map(|w| w.remaining_percent().map(|n| (&w.label, n)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
        {
            fields.push((
                if zh { "最低余量" } else { "Lowest left" },
                format!("{}  {}", short_window_name(name), quota_percent(amount)),
                quota_ink(Some(amount), tint),
            ));
        }
        if fields.len() < 4
            && let Some(pace) = shown.and_then(|w| active_pace(w, &card.windows, now))
        {
            let (summary, pace_col) = compact_pace_summary(pace, zh);
            fields.push((if zh { "消耗预计" } else { "Pace" }, summary, pace_col));
        }
        if (fields.len() < 2 || (rows > 2 && fields.len() < 4))
            && let Some(prev) = shown.and_then(|w| w.previous_reset.as_ref())
        {
            fields.push((
                if zh { "上轮剩余" } else { "Prev. left" },
                quota_percent(prev.remaining_percent),
                WHITE,
            ));
        }
        if fields.len() < 2
            && let Some(w) = shown.filter(|w| w.resets_at.is_some())
        {
            fields.push((if zh { "重置时间" } else { "Reset at" }, reset_local(w.resets_at), WHITE));
        }
        for (i, (label, value, col)) in fields.iter().take(4).enumerate() {
            let y = 299 + i as i32 * 23;
            if ui.hit(14, y - 11, 271, 23) {
                c.highlight(14, y - 10, 271, 21, *col);
                let extra = if let Some(ev) = forecast
                    .and_then(|f| f.display_event())
                    .filter(|_| matches!(*label, "官方预告" | "官方重置" | "重置额度" | "Forecast" | "Official" | "Banked"))
                {
                    let sig = zgs_core::reset_forecast::signal_label(&ev.signal, zh);
                    let summary = ev.display_summary(zh);
                    let src = ev.via.as_deref().unwrap_or(ev.source.as_str());
                    if let Some(exp) = ev.expected_at {
                        let exp_local = exp.with_timezone(&Local);
                        let (_, tz_full) = zgs_core::reset_forecast::local_tz_labels(exp_local, zh);
                        let ts = exp_local.format("%m/%d %H:%M");
                        let rem_s = fmt_reset_short(Some(exp), now, zh);
                        if ev.is_expected_time_exact() {
                            if ev.deadline {
                                if zh {
                                    format!("{sig} · 最晚 {tz_full} {ts} 前（{rem_s}） · {summary} ({src})")
                                } else {
                                    format!("{sig} · By {ts} {tz_full} ({rem_s}) · {summary} ({src})")
                                }
                            } else if zh {
                                format!("{sig} · 预计 {tz_full} {ts}（{rem_s}） · {summary} ({src})")
                            } else {
                                format!("{sig} · ETA {ts} {tz_full} ({rem_s}) · {summary} ({src})")
                            }
                        } else if exp > now {
                            if zh {
                                format!("{sig} · 大致 {tz_full} {ts} 前（约 {rem_s} 内，未定具体钟点） · {summary} ({src})")
                            } else {
                                format!("{sig} · Approx. by {ts} {tz_full} (~{rem_s}, hour TBD) · {summary} ({src})")
                            }
                        } else if zh {
                            format!("{sig} · 大致 {tz_full} {ts} 前（待确认） · {summary} ({src})")
                        } else {
                            format!("{sig} · Approx. by {ts} {tz_full} (pending) · {summary} ({src})")
                        }
                    } else if matches!(ev.signal.as_str(), "imminent" | "precursor") {
                        if zh {
                            format!("{sig} · 具体时间未定 · {summary} ({src})")
                        } else {
                            format!("{sig} · Time TBD · {summary} ({src})")
                        }
                    } else {
                        format!("{sig} · {summary} ({src})")
                    }
                } else if let Some(rc) =
                    card.reset_cards.as_ref().filter(|_| matches!(*label, "重置卡" | "Reset cards"))
                {
                    let n = rc.applicable_count.map(|n| n.to_string()).unwrap_or_else(|| "—".into());
                    let date = reset_local(rc.next_expiry);
                    if zh {
                        format!("可用于主额度 {n} 张    ·    最近到期 {date}")
                    } else {
                        format!("Applicable {n}   ·   First expiry {date}")
                    }
                } else if matches!(*label, "本账号今日" | "Account today") {
                    let mut parts = vec![format!(
                        "{label}  {value} ({})",
                        if zh { "本机自然日" } else { "local day" }
                    )];
                    if let Some(plat) = platform_today {
                        parts.push(format!(
                            "{} {} tok",
                            if zh { "本平台今日" } else { "Provider today" },
                            fmt_tokens_short(plat)
                        ));
                    }
                    if let Some(life) = card.account_lifetime_tokens.filter(|&v| v > 0) {
                        parts.push(format!(
                            "{} {} tok",
                            if zh { "账号累计" } else { "Lifetime" },
                            fmt_tokens_short(life)
                        ));
                    }
                    parts.join("   ·   ")
                } else if matches!(*label, "消耗预计" | "Pace") {
                    if let Some((w, p)) = shown.and_then(|w| active_pace(w, &card.windows, now).map(|p| (w, p))) {
                        format!("{}  ·  {}", w.label, if zh { &p.label_zh } else { &p.label_en })
                    } else {
                        format!("{label}   {value}")
                    }
                } else if matches!(*label, "上轮剩余" | "Prev. left") {
                    if let Some((w, pr)) = shown.and_then(|w| w.previous_reset.as_ref().map(|p| (w, p))) {
                        let captured = pr.captured_at.with_timezone(&Local).format("%m/%d %H:%M");
                        format!("{}  ·  {label} {value} ({captured})", w.label)
                    } else {
                        format!("{label}   {value}")
                    }
                } else {
                    format!("{label}   {value}")
                };
                c.inspect("benefits", *col, extra);
            }
            c.text(Small, DIM, 22, y, 88, *label);
            c.text(Right, *col, 112, y, 165, value);
        }
        c.text(Body, WHITE, 320, 82, 132, if zh { "配额窗口" } else { "Quota windows" });
        c.text(
            Detail,
            DIM,
            443,
            82,
            171,
            if count > 4 {
                if zh {
                    format!("{}–{} / {count}   滚轮浏览", offset + 1, offset + 4)
                } else {
                    format!("{}–{} / {count}   Scroll", offset + 1, offset + 4)
                }
            } else if zh {
                "剩余  /  重置时间".to_owned()
            } else {
                "Left  /  resets".into()
            },
        );
        if count == 0 {
            c.text(
                Body,
                if card.error.is_some() { ROSE } else { DIM },
                320,
                138,
                295,
                card.error.as_deref().unwrap_or(if zh { "暂无配额读数" } else { "No quota reading" }),
            );
        }
        let (base_y, hl_dy, hl_dh, bar_dy, bar_h, reset_dy, pace_dy) = if multi_avg_band {
            (108, 10, 2, 11, 5, 23, 36)
        } else if rows >= 4 {
            (111, 12, 3, 12, 5, 26, 42)
        } else {
            (113, 12, 3, 14, 6, 33, 51)
        };
        for (i, w) in card.windows.iter().skip(offset).take(c.2.capacity).enumerate() {
            let y = base_y + i as i32 * pitch;
            let rem = w.remaining_percent();
            let chosen = selected.is_some_and(|s| std::ptr::eq(s, w));
            let main = primary.is_some_and(|s| std::ptr::eq(s, w));
            let col = quota_ink(rem, tint);
            let resolved = resolve_window_estimate(w, zh);
            if chosen {
                c.highlight(310, y - hl_dy, 312, pitch - hl_dh, col);
                let prior = w
                    .previous_reset
                    .as_ref()
                    .map(|pr| {
                        let captured = pr.captured_at.with_timezone(&Local).format("%m/%d %H:%M");
                        format!(
                            "  ·  {} {} ({captured})",
                            if zh { "上轮余" } else { "Prev" },
                            quota_percent(pr.remaining_percent)
                        )
                    })
                    .unwrap_or_default();
                let pace_detail = active_pace(w, &card.windows, now)
                    .map(|p| format!("  ·  {}", if zh { &p.label_zh } else { &p.label_en }))
                    .unwrap_or_default();
                let est_detail = resolved
                    .as_ref()
                    .map(|est| format_estimate_inspect(est, zh))
                    .unwrap_or_default();
                let line = if !est_detail.is_empty() {
                    format!("{}  ·  {est_detail}{prior}{pace_detail}", w.label)
                } else {
                    format!(
                        "{}     {} {}{prior}{pace_detail}",
                        w.label,
                        if zh { "重置" } else { "Resets" },
                        reset_local(w.resets_at)
                    )
                };
                c.inspect("quota", col, line);
            }
            let label = if main {
                format!("{}  ·  {}", w.label, if zh { "主窗口" } else { "Primary" })
            } else {
                w.label.clone()
            };
            c.text(Body, if main || chosen { WHITE } else { TEXT }, 320, y, 208, label);
            c.text(
                Right,
                col,
                531,
                y,
                84,
                if w.unlimited { "∞".into() } else { rem.map(quota_percent).unwrap_or_else(|| "—".into()) },
            );
            c.bar(320, y + bar_dy, 295, bar_h, rem, col);
            let reset_y = y + reset_dy;
            let idle_unstarted =
                w.resets_at.is_none() && !w.unlimited && w.used_percent.is_some_and(|u| u < 0.5);
            if w.resets_at.is_some() {
                c.text(Small, DIM, 320, reset_y, 158, reset_local(w.resets_at));
                c.text(Detail, TEXT, 478, reset_y, 137, fmt_reset_short(w.resets_at, now, zh));
            } else {
                let status_line = if w.unlimited {
                    if zh { "不限额度" } else { "Unlimited quota" }
                } else if idle_unstarted {
                    if zh { "尚未触发本轮周期" } else { "Cycle starts on first use" }
                } else if zh {
                    "重置时间未提供"
                } else {
                    "Reset time unavailable"
                };
                c.text(Small, DIM, 320, reset_y, 295, status_line);
            }
            let pace = active_pace(w, &card.windows, now);
            let reset_passed = w.resets_at.is_some_and(|r| r <= now);
            let msg = pace
                .map(|p| if zh { &p.label_zh } else { &p.label_en })
                .or_else(|| (!reset_passed && w.pace.is_none()).then_some(w.pace_hint.as_ref()).flatten())
                .cloned()
                .unwrap_or_else(|| {
                    if reset_passed && w.used_percent.is_some_and(|u| u >= 1.0) {
                        if zh { "重置时间已到 · 待刷新".into() } else { "Reset reached · Refreshing".into() }
                    } else if idle_unstarted {
                        if zh { "已用 0% · 满额待用".into() } else { "Used 0% · Ready".into() }
                    } else {
                        format!("{} {}", if zh { "已用" } else { "Used" }, percent(w.used_percent))
                    }
                });
            let pace_ink = match pace.map(|p| p.status.as_str()) {
                Some("exhausted" | "weekly_blocked") => ROSE,
                Some("warning") => GOLD,
                _ => DIM,
            };
            let warning = pace.is_some_and(|p| p.status != "safe");
            let pace_y = y + pace_dy;
            if rows > 2
                && let Some(pr) = w.previous_reset.as_ref()
            {
                let prev_txt = format!(
                    "{} {}",
                    if zh { "上轮余" } else { "Prev" },
                    quota_percent(pr.remaining_percent)
                );
                let pill_w = (estimate_small_text_width(&prev_txt) + 14).clamp(64, 114);
                let pill_x = 615 - pill_w;
                let pace_w = (pill_x - 320 - 6).max(80);
                c.text(Small, pace_ink, 320, pace_y, pace_w, msg);
                c.tile(pill_x, pace_y - 8, pill_w, 16, 5, WHITE, 14);
                c.text(Detail, TEXT, pill_x + 4, pace_y, pill_w - 8, prev_txt);
            } else {
                c.text(Small, pace_ink, 320, pace_y, 295, msg);
            }
            if rows == 2 {
                let prev = w
                    .previous_reset
                    .as_ref()
                    .map(|v| quota_percent(v.remaining_percent))
                    .unwrap_or_else(|| "—".into());
                let forecast = pace
                    .and_then(|p| p.projected_remaining_percent)
                    .map(quota_percent)
                    .unwrap_or_else(|| "—".into());
                let (tile_h, prev_top, prev_mid, est_top, est_mid) = if multi_avg_band {
                    (18, y + 46, y + 55, y + 67, y + 76)
                } else {
                    (24, y + 66, y + 78, y + 94, y + 106)
                };
                c.tile(320, prev_top, 295, tile_h, 6, WHITE, 10);
                c.text(
                    Small,
                    TEXT,
                    329,
                    prev_mid,
                    135,
                    format!("{}  {prev}", if zh { "上轮余" } else { "Prev" }),
                );
                c.text(
                    Detail,
                    if warning { pace_ink } else { TEXT },
                    462,
                    prev_mid,
                    144,
                    format!("{}  {forecast}", if zh { "预计重置时余" } else { "Forecast" }),
                );
                if let Some(est) = &resolved {
                    let has_cap = est.capacity_tokens.is_some() || est.capacity_usd.is_some();
                    let warn_multi = est.multi_device_partial && !est.capacity_is_history;
                    let pill_accent = if warn_multi {
                        GOLD
                    } else if has_cap {
                        MINT
                    } else {
                        WHITE
                    };
                    c.tile(
                        320,
                        est_top,
                        295,
                        tile_h,
                        6,
                        pill_accent,
                        if has_cap { 16 } else { 10 },
                    );
                    let (left_txt, right_txt) = format_estimate_pill(est, zh);
                    c.text(Small, if has_cap { WHITE } else { TEXT }, 329, est_mid, 138, left_txt);
                    c.text(
                        Detail,
                        if warn_multi {
                            GOLD
                        } else if has_cap {
                            MINT
                        } else {
                            DIM
                        },
                        466,
                        est_mid,
                        140,
                        right_txt,
                    );
                }
            }
        }
        if let Some(est) = avg_est {
            if count == 1 {
                draw_quota_averages_band(&mut c, ui, est, tint, zh, 241, false);
            } else if multi_avg_band {
                draw_quota_averages_band(&mut c, ui, est, tint, zh, 298, true);
            }
        }
        c
    }

    pub(crate) fn router(r: &RouterOverview, scope: &str, ui: &PreviewState, zh: bool) -> Self {
        let date = Local::now().format("%Y-%m-%d").to_string();
        let now = if r.stale { r.observed_at } else { None }
            .unwrap_or_else(Utc::now).timestamp_millis() as f64 / 1000.;
        let status = match (r.available, r.stale, r.state.as_str(), zh) {
            (false, _, _, true) => "未连接",
            (false, _, _, _) => "Offline",
            (_, true, _, true) => "数据过期",
            (_, true, _, _) => "Stale",
            (_, _, "running", true) => "运行中",
            (_, _, "queued", true) => "排队中",
            (_, _, "cleanup", true) => "清理中",
            (_, _, "idle", true) => "空闲",
            (_, _, state, _) => state,
        };
        let compute_adm: Option<zgs_core::router::ComputeAdmissionSummary> = r
            .compute_admission
            .clone()
            .or_else(|| {
                r.verify_overview
                    .as_ref()
                    .and_then(|v| v.get("computeAdmission"))
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
            });
        let footer = if let Some(adm) = compute_adm.as_ref().filter(|a| !a.summary(zh).is_empty()) {
            let text = adm.summary(zh);
            if r.attention {
                if zh { format!("⚠ {text}") } else { format!("! {text}") }
            } else {
                text.to_string()
            }
        } else if r.attention {
            if zh { "有任务需要处理".into() } else { "Attention required".into() }
        } else {
            format!("{}   {}", if zh { "项目" } else { "Projects" }, r.projects.len())
        };
        let mut c = Self::shell(
            ui,
            zh,
            "Router",
            &if zh {
                format!(
                    "运行 {}    排队 {}    验证队列 {}",
                    r.running_count, r.queued_count, r.verify_queued_count
                )
            } else {
                format!(
                    "{} running    {} queued    {} verify",
                    r.running_count, r.queued_count, r.verify_queued_count
                )
            },
            status,
            if !r.available || r.stale || r.attention { GOLD } else { MINT },
            &footer,
        );
        if !r.available {
            c.text(
                Title,
                WHITE,
                28,
                175,
                565,
                if zh { "未连接本地 Router 服务" } else { "Local Router service unavailable" },
            );
            c.text(Body, DIM, 28, 211, 565, r.error.as_deref().unwrap_or("127.0.0.1:18762 / 18761"));
            return c;
        }
        c.split();
        let hover_scope = ui.hit(14, 66, 270, 98);
        let scope =
            if hover_scope { if scope.eq_ignore_ascii_case("today") { "all" } else { "today" } } else { scope };
        if hover_scope {
            c.highlight(14, 66, 270, 98, BLUE);
            c.inspect(
                "scope",
                BLUE,
                if zh {
                    "临时切换统计时段，移开后恢复"
                } else {
                    "Alternate period · Move away to restore"
                },
            );
        }
        let mut summary = RouterDurationSummary::from_days(&r.history_days, scope, &date);
        let mut today = scope.eq_ignore_ascii_case("today");
        if today && summary.total == 0 && !hover_scope {
            summary = RouterDurationSummary::from_days(&r.history_days, "all", &date);
            today = false;
        }
        c.text(
            Body,
            TEXT,
            23,
            82,
            250,
            match (today, zh) {
                (true, true) => "今日总占用",
                (false, true) => "累计总占用",
                (true, _) => "Today occupied",
                _ => "All occupied",
            },
        );
        c.text(Hero, WHITE, 21, 119, 259, fmt_slot_duration(summary.occupied_seconds));
        let avg = summary.avg_occupied_seconds.map(fmt_slot_duration).unwrap_or_else(|| "—".into());
        c.text(
            Small,
            DIM,
            23,
            154,
            252,
            if zh {
                format!("{} 条任务  ·  平均占用 {avg}", summary.total)
            } else {
                format!("{} jobs  ·  {avg} average", summary.total)
            },
        );
        let times = [
            (if zh { "执行" } else { "Execution" }, summary.editor_active_seconds, MINT),
            (if zh { "清理" } else { "Cleanup" }, summary.cleanup_seconds, BLUE),
            (if zh { "准备" } else { "Overhead" }, summary.other_seconds, LILAC),
            (if zh { "未拆分" } else { "Unclassified" }, summary.unmeasured_seconds, GOLD),
        ];
        let mut x = 22;
        c.tile(x, 177, 255, 9, 4, WHITE, 22);
        for (i, (label, secs, color)) in times.into_iter().enumerate() {
            let ratio = if summary.occupied_seconds > 0.0 { secs / summary.occupied_seconds } else { 0.0 };
            let width = ((ratio * 255.).round() as i32).clamp(0, 277 - x);
            c.tile(x, 177, width, 9, 2, color, 255);
            x += width;
            let y = 212 + i as i32 * 29;
            if ui.hit(14, y - 14, 270, 29) || ui.hit(x - width, 170, width, 22) {
                c.highlight(14, y - 13, 270, 26, color);
                c.inspect(
                    "duration",
                    color,
                    format!(
                        "{}    ·    {:.1}s    ·    {:.1}%     ·     {} {}",
                        label,
                        secs,
                        ratio * 100.,
                        summary.measured_count,
                        if zh { "条有计时记录" } else { "timed jobs" }
                    ),
                );
            }
            c.tile(23, y - 3, 7, 7, 3, color, 255);
            c.text(Body, TEXT, 39, y, 111, label);
            c.text(Right, WHITE, 150, y, 79, fmt_slot_duration(secs));
            c.text(Detail, DIM, 229, y, 48, format!("{:.0}%", ratio * 100.));
        }
        c.line(22, 322, 253);
        let blocked_cnt = r
            .verify_blocked_count
            .max(r.verify_overview.as_ref().map_or(0, zgs_core::router::verify_blocked_count));
        if blocked_cnt > 0 {
            for (i, (label, value, col)) in [
                (if zh { "成功" } else { "Done" }, summary.completed, MINT),
                (if zh { "失败" } else { "Failed" }, summary.failed, ROSE),
                (if zh { "取消" } else { "Cancel" }, summary.cancelled, DIM),
                (if zh { "历史阻塞" } else { "Hist blk" }, blocked_cnt, GOLD),
            ]
            .into_iter()
            .enumerate()
            {
                let x = 22 + i as i32 * 64;
                c.text(Number, col, x, 347, 60, value.to_string());
                c.text(Small, DIM, x, 369, 60, label);
            }
            if ui.hit(210, 330, 68, 48) {
                c.highlight(210, 330, 68, 48, GOLD);
                c.inspect(
                    "blocked",
                    GOLD,
                    if zh {
                        format!("历史 blocked_needs_operator {blocked_cnt} 条 · 与当前运行任务隔离")
                    } else {
                        format!("{blocked_cnt} historical blocked_needs_operator · isolated from live runs")
                    },
                );
            }
        } else {
            for (i, (label, value, col)) in [
                (if zh { "成功" } else { "Done" }, summary.completed, MINT),
                (if zh { "失败" } else { "Failed" }, summary.failed, ROSE),
                (if zh { "取消" } else { "Cancelled" }, summary.cancelled, DIM),
            ]
            .into_iter()
            .enumerate()
            {
                let x = 22 + i as i32 * 89;
                c.text(Number, col, x, 347, 75, value.to_string());
                c.text(Small, DIM, x, 369, 75, label);
            }
        }
        if let Some(adm) = compute_adm.as_ref().filter(|a| !a.summary(zh).is_empty())
            && ui.hit(14, 392, 390, 32)
        {
            let mut parts = vec![adm.engine.clone()];
            if let Some(seq) = adm.target_seq {
                parts.push(format!("#{seq}"));
            }
            if let Some(rev) = adm.revision.as_deref() {
                parts.push(rev.chars().take(7).collect());
            }
            if let Some(mb) = adm.available_mb {
                parts.push(format!("RAM {:.1}G", mb / 1024.0));
            }
            if let Some(cpu) = adm.cpu_percent {
                parts.push(format!("CPU {:.0}%", cpu));
            }
            parts.push(adm.summary(zh).to_string());
            c.inspect("admission", if r.attention { GOLD } else { BLUE }, parts.join(" · "));
        }
        let list = |field: &str| {
            r.verify_overview
                .as_ref()
                .and_then(|v| v.get(field))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        let all_slots = list("slots");
        let mut slots: Vec<_> = all_slots.iter().collect();
        slots.sort_by_key(|v| match v["state"].as_str() {
            Some("offline") => 3,
            Some("idle" | "clean") => 2,
            _ if v["currentLease"].is_object() => 0,
            _ => 1,
        });
        let active = list("active");
        let queue = list("queued");
        let jobs = r.active_views.iter().filter_map(|v| direct_view_active_request(v).map(|a| (v, a)));
        // All groups share the viewport. Headers consume a line, never a separate item cap.
        let mut rows: Vec<(String, String, u32, bool, Option<String>)> = Vec::new();
        let mut row = |left: String, right: String, col: u32, header: bool, detail: Option<String>| {
            rows.push((left, right, col, header, detail))
        };
        let mut jobs = jobs.peekable();
        let has_runs = jobs.peek().is_some();
        let has_queue = !queue.is_empty() || !r.direct_queued.is_empty();
        if has_runs {
            row(if zh { "正在执行" } else { "Running" }.into(), String::new(), DIM, true, None);
            for (v, a) in jobs {
                let label = join_task(v, a);
                let duration = a["elapsedSeconds"].as_f64()
                    .or_else(|| zgs_core::router::direct_started_at(a).map(|t| now - t))
                    .map(fmt_elapsed_short).unwrap_or_else(|| "—".into());
                row(label, duration, MINT, false, None);
            }
        }
        if !slots.is_empty() {
            let title = if zh { "验证槽位" } else { "Verify slots" };
            row(format!("{title} ({})", slots.len()), if zh { "占槽" } else { "Occupied" }.into(), DIM, true, None);
            for v in &slots {
                let lease = &v["currentLease"];
                let job = lease["activeIndex"].as_u64().and_then(|i| active.get(i as usize));
                let slot_name = zgs_core::router::resolve_slot_display_name(v, all_slots);
                let hint = job.map(|a| field(a, &["displayName", "sourceTaskId", "phase"])).unwrap_or("");
                let (text, col) = match v["state"].as_str() {
                    Some("clean" | "idle") => (if zh { "空闲" } else { "Idle" }.into(), DIM),
                    Some("dirty_blocked") => (if zh { "阻塞" } else { "Blocked" }.into(), ROSE),
                    Some("offline") => (if zh { "离线" } else { "Offline" }.into(), DIM),
                    Some("cleanup" | "reclaiming") => (if zh { "清理中" } else { "Cleanup" }.into(), GOLD),
                    Some("recovering") => (if zh { "恢复中" } else { "Recovery" }.into(), GOLD),
                    _ if lease.is_object() => (
                        lease["occupiedSince"].as_f64().map(|t| fmt_elapsed_short(now - t))
                            .unwrap_or_else(|| if zh { "占用中" } else { "Busy" }.into()), MINT),
                    _ => (if zh { "未知" } else { "Unknown" }.into(), DIM),
                };
                let host = v["hostLabel"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .or_else(|| {
                        v["hostId"]
                            .as_str()
                            .map(zgs_core::router::format_host_label)
                            .filter(|s| !s.is_empty())
                    });
                let checkin = v["canCheckin"]
                    .as_bool()
                    .or_else(|| zgs_core::router::slot_has_checkin(v));
                let rev = v["revisionLabel"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .or_else(|| zgs_core::router::format_slot_revision(v));
                let has_v6_meta = host.is_some() || checkin.is_some() || rev.is_some();
                let wait = lease["queueSeconds"].as_f64();
                let (left, detail) = if !has_v6_meta {
                    let left = join_label(&slot_name, hint);
                    let detail = wait.map(|w| {
                        let queued = fmt_elapsed_short(w);
                        if zh {
                            format!("占槽 {text}  ·  排队 {queued}  ·  {left}")
                        } else {
                            format!("Occupied {text}  ·  Waited {queued}  ·  {left}")
                        }
                    });
                    (left, detail)
                } else {
                    let cap_lbl = match checkin {
                        Some(true) => if zh { "签入" } else { "Checkin" },
                        Some(false) => if zh { "仅验" } else { "Verify" },
                        None => "",
                    };
                    let prefix = match host.as_deref() {
                        Some(h) => format!("[{h}] {slot_name}"),
                        None => slot_name.clone(),
                    };
                    let mut meta_bits: Vec<&str> = Vec::new();
                    if !cap_lbl.is_empty() {
                        meta_bits.push(cap_lbl);
                    }
                    if let Some(r_str) = rev.as_deref() {
                        meta_bits.push(r_str);
                    }
                    let left = if !hint.is_empty() {
                        if !cap_lbl.is_empty() {
                            format!("{prefix} · {cap_lbl} · {hint}")
                        } else {
                            format!("{prefix} · {hint}")
                        }
                    } else if !meta_bits.is_empty() {
                        format!("{prefix} · {}", meta_bits.join(" "))
                    } else {
                        prefix.clone()
                    };
                    let mut full_bits: Vec<&str> = Vec::new();
                    if let Some(h) = host.as_deref() {
                        full_bits.push(h);
                    }
                    if !cap_lbl.is_empty() {
                        full_bits.push(cap_lbl);
                    }
                    if let Some(r_str) = rev.as_deref() {
                        full_bits.push(r_str);
                    }
                    let tag = format!("[{}]", full_bits.join(" · "));
                    let detail = if let Some(w) = wait {
                        let queued = fmt_elapsed_short(w);
                        if zh {
                            format!("占槽 {text} · 排队 {queued} · {tag} {slot_name} · {hint}")
                        } else {
                            format!("Occupied {text} · Waited {queued} · {tag} {slot_name} · {hint}")
                        }
                    } else if !hint.is_empty() {
                        if zh {
                            format!("占槽 {text} · {tag} {slot_name} · {hint}")
                        } else {
                            format!("Occupied {text} · {tag} {slot_name} · {hint}")
                        }
                    } else {
                        let err = v["lastError"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| format!(" · {s}"))
                            .unwrap_or_default();
                        format!("{tag} {slot_name} · {text}{err}")
                    };
                    (left, Some(detail))
                };
                row(left, text, col, false, detail);
            }
        }
        if has_queue {
            row(
                if zh { "等待队列" } else { "Queued" }.into(),
                format!("{}", queue.len() + r.direct_queued.len()),
                DIM,
                true,
                None,
            );
            for q in queue.iter().chain(&r.direct_queued) {
                let d = zgs_core::router::queue_since(q).map(|from| fmt_elapsed_short(now - from)).unwrap_or_default();
                row(
                    join_task(q, q),
                    if d.is_empty() {
                        field(q, &["verifyKind", "kind"]).into()
                    } else if zh {
                        format!("等 {d}")
                    } else {
                        format!("Wait {d}")
                    },
                    GOLD,
                    false,
                    None,
                );
            }
        }
        if let Some(g) = r.godot_admission.as_ref() {
            let has_godot_work = g.active_count > 0 || g.queued_count > 0;
            let godot_today = r.godot_today.as_ref().filter(|d| d.runs > 0 && d.day == date);
            let unity_today_avg = RouterDurationSummary::from_days(&r.history_days, "today", &date)
                .avg_occupied_seconds
                .filter(|&v| v.is_finite() && v >= 0.1);
            let g_verify_med = godot_today.and_then(|gt| {
                if gt.verify_runs > 0 {
                    gt.verify_median_exec_seconds
                } else if gt.record_runs == 0 {
                    Some(gt.median_exec_seconds)
                } else {
                    None
                }
            });
            let speed_tag = match (unity_today_avg, g_verify_med.filter(|&v| v.is_finite() && v >= 0.1)) {
                (Some(u), Some(gd)) => {
                    let ratio = u / gd;
                    if ratio.is_finite() && ratio >= 1.15 {
                        let fmt_r = if ratio >= 10.0 { format!("{:.0}x", ratio) } else { format!("{:.1}x", ratio) };
                        Some(if zh { format!("快 {fmt_r}") } else { format!("{fmt_r} faster") })
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let title = if let Some(gt) = godot_today {
                let m5_pct = ((gt.m5_runs as f64 / gt.runs as f64) * 100.0).round() as i64;
                if let Some(tag) = speed_tag.as_deref() {
                    if zh {
                        format!("Godot ({}/{}) · {}条 · {tag} (M5 {}%)", g.active_count, g.queued_count, gt.runs, m5_pct)
                    } else {
                        format!("Godot ({}/{}) · {} · {tag} (M5 {}%)", g.active_count, g.queued_count, gt.runs, m5_pct)
                    }
                } else if zh {
                    format!("Godot ({}/{}) · 今日 {} 条 (M5 {}%)", g.active_count, g.queued_count, gt.runs, m5_pct)
                } else {
                    format!("Godot ({}/{}) · {} today (M5 {}%)", g.active_count, g.queued_count, gt.runs, m5_pct)
                }
            } else if zh {
                format!("Godot 调度 ({}/{})", g.active_count, g.queued_count)
            } else {
                format!("Godot ({}/{})", g.active_count, g.queued_count)
            };
            let right_hdr = if g.legacy_waiter_count > 0 {
                if zh {
                    format!("旧副本 {}", g.legacy_waiter_count)
                } else {
                    format!("{} legacy", g.legacy_waiter_count)
                }
            } else if g.active_exclusive_count > 0 {
                if zh { "GPU 独占" } else { "GPU Excl" }.into()
            } else if g.active_gpu_count > 0 {
                if zh { "GPU 并发" } else { "GPU Shared" }.into()
            } else if has_godot_work {
                "CPU".into()
            } else {
                if zh { "空闲" } else { "Idle" }.into()
            };
            row(
                title,
                right_hdr,
                if g.legacy_waiter_count > 0 { GOLD } else { DIM },
                true,
                None,
            );
            if !has_godot_work {
                let (left, right, detail) = if let Some(gt) = godot_today {
                    let occ = fmt_slot_duration(gt.occupied_seconds);
                    let med = fmt_slot_duration(g_verify_med.unwrap_or(gt.median_exec_seconds));
                    let exclude_note = gt.record_runs > 0 && gt.verify_runs > 0;
                    let left = if zh {
                        if exclude_note {
                            format!("今日占 {occ} · 验测中位 {med} · 通过 {}/{}", gt.passed, gt.runs)
                        } else {
                            format!("今日占 {occ} · 中位 {med} · 通过 {}/{}", gt.passed, gt.runs)
                        }
                    } else if exclude_note {
                        format!("Today {occ} · verify {med} · {}/{} pass", gt.passed, gt.runs)
                    } else {
                        format!("Today {occ} · med {med} · {}/{} pass", gt.passed, gt.runs)
                    };
                    let right = if zh { "空闲" } else { "Idle" }.into();
                    let detail = if zh {
                        format!(
                            "Godot 今日 {} 条（M5 {} / 9950 {}）· 占 {occ} · {}中位 {med}{} · 详细见 Zero OS 算力中心",
                            gt.runs,
                            gt.m5_runs,
                            gt.local_runs,
                            if exclude_note { "验测" } else { "" },
                            if exclude_note { "（不含录屏）" } else { "" },
                        )
                    } else {
                        format!(
                            "Godot {} today (M5 {} / 9950 {}) · {occ} · med {med}{} · details in Zero OS Compute Center",
                            gt.runs,
                            gt.m5_runs,
                            gt.local_runs,
                            if exclude_note { " (excl. record)" } else { "" },
                        )
                    };
                    (left, right, detail)
                } else {
                    let left = if zh {
                        "动态并发池 · GPU / CPU"
                    } else {
                        "Dynamic pool · GPU / CPU"
                    }
                    .into();
                    let right = if zh { "空闲" } else { "Idle" }.into();
                    let detail = if zh {
                        format!("Godot 调度空闲 · scope {} · 当前无运行或排队任务", g.scope)
                    } else {
                        format!("Godot scheduler idle · scope {} · No active or queued jobs", g.scope)
                    };
                    (left, right, detail)
                };
                row(left, right, DIM, false, Some(detail));
            }
            let lane_tag = |gpu: bool, ex: bool| match (gpu, ex, zh) {
                (true, true, true) => "GPU独占",
                (true, true, false) => "GPU-EX",
                (true, false, _) => "GPU",
                (false, _, _) => "CPU",
            };
            for a in &g.active {
                let lane = lane_tag(a.gpu, a.exclusive);
                let host_prefix = a.host.as_deref().map(|h| format!("[{h}] ")).unwrap_or_default();
                let dur = a
                    .since_unix
                    .map(|t| fmt_elapsed_short((now - t).max(0.0)))
                    .unwrap_or_else(|| if zh { "运行中" } else { "Run" }.into());
                let name = match a.project.as_deref() {
                    Some(p) if !p.eq_ignore_ascii_case(&a.mode) => format!("{p} · {}", a.mode),
                    _ => a.mode.clone(),
                };
                let left = format!("{host_prefix}[{lane}] {name}");
                let detail = if zh {
                    format!("Godot 运行 {dur} · {host_prefix}[{lane}] {name} · PID {}", a.pid)
                } else {
                    format!("Godot running {dur} · {host_prefix}[{lane}] {name} · PID {}", a.pid)
                };
                row(left, dur, if a.exclusive { BLUE } else { MINT }, false, Some(detail));
            }
            for q in &g.queued {
                let lane = lane_tag(q.gpu, q.exclusive);
                let seq = q.seq.map(|s| format!("#{s}")).unwrap_or_else(|| "#?".into());
                let target = q.project.as_deref().unwrap_or(&q.mode);
                let name = match q.project.as_deref() {
                    Some(p) if !p.eq_ignore_ascii_case(&q.mode) => format!("{p} · {}", q.mode),
                    _ => q.mode.clone(),
                };
                let legacy_tag = if q.gpu && q.fair_level == 0 {
                    if zh { " [旧版]" } else { " [old]" }
                } else {
                    ""
                };
                let wait = q
                    .since_unix
                    .map(|t| fmt_elapsed_short((now - t).max(0.0)))
                    .unwrap_or_default();
                let right = if wait.is_empty() {
                    seq.clone()
                } else if zh {
                    format!("等 {wait}")
                } else {
                    format!("Wait {wait}")
                };
                let fair_txt = match (q.fair_level, zh) {
                    (0, true) => "旧版副本",
                    (0, false) => "legacy",
                    (1, _) => "fair-v1",
                    _ => "fair-v2",
                };
                let left = format!("{seq} [{lane}] {target}{legacy_tag}");
                let detail = if zh {
                    format!("Godot 排队 {seq} · {right} · [{lane}] {name} · {fair_txt} · PID {}", q.pid)
                } else {
                    format!("Godot queued {seq} · {right} · [{lane}] {name} · {fair_txt} · PID {}", q.pid)
                };
                row(
                    left,
                    right,
                    if q.gpu && q.fair_level == 0 { ROSE } else { GOLD },
                    false,
                    Some(detail),
                );
            }
        }
        let has_rows = !rows.is_empty();
        let start = c.list(ui, rows.len(), 12, 70, 306);
        if c.2.max() > 0 {
            c.inspect("range", DIM, format!("{}    {}", c.2.range(), if zh { "滚轮浏览" } else { "Scroll" }));
        }
        for (i, (left, right, col, header, detail_override)) in rows.into_iter().skip(start).take(c.2.capacity).enumerate() {
            let y = 82 + i as i32 * 26;
            if header && i > 0 {
                c.line(320, y - 14, 295);
            }
            if !header && ui.hit(310, y - 12, 308, 26) {
                c.highlight(310, y - 12, 308, 25, col);
                let detail = detail_override.unwrap_or_else(|| join_label(&left, &right));
                c.inspect("task", col, detail);
            }
            c.text(Body, if header { WHITE } else { TEXT }, 320, y, 218, left);
            c.text(Detail, col, 539, y, 77, right);
        }
        if !has_rows {
            c.text(
                Body,
                DIM,
                320,
                121,
                280,
                if zh { "当前无运行或排队任务" } else { "No active or queued jobs" },
            );
        }
        c
    }
}

fn field<'a>(v: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter().find_map(|k| v.get(*k)?.as_str().filter(|s| !s.is_empty())).unwrap_or("")
}
fn join_label(a: &str, b: &str) -> String {
    if a.is_empty() || a == b {
        b.into()
    } else if b.is_empty() {
        a.into()
    } else {
        format!("{a}  ·  {b}")
    }
}
fn join_task(v: &Value, a: &Value) -> String {
    join_label(
        field(v, &["projectName", "repoBranchKey", "target", "project", "projectKey"]),
        field(a, &["displayName", "headline", "task", "sourceTaskId", "requestId"]),
    )
}
fn speed(v: Option<f64>) -> String {
    v.map(|n| format!("{}/s", fmt_bytes_short(n))).unwrap_or_else(|| "—".into())
}
fn provider_card_title(provider: &str) -> &'static str {
    match provider {
        "antigravity" | "agy" => "Antigravity",
        "codex" => "Codex",
        "claude" => "Claude",
        "grok" => "Grok",
        "copilot" => "Copilot",
        "cursor" => "Cursor",
        "opencode" => "OpenCode",
        "openrouter" => "OpenRouter",
        "deepseek" => "DeepSeek",
        "xai" => "xAI",
        _ => "Account",
    }
}

fn compact_plan_badge(raw: &str) -> String {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();
    if low == "ultra" || low.contains("ai ultra") || low.contains("ultra-tier") {
        return "Ultra".into();
    }
    if low == "pro" || low.contains("ai pro") || low.contains("pro-tier") {
        return "Pro".into();
    }
    if low == "free" || low.contains("ai free") || low.contains("free-tier") {
        return "Free".into();
    }
    if low == "plus" {
        return "Plus".into();
    }
    if low == "team" {
        return "Team".into();
    }
    if low == "individual" {
        return "Individual".into();
    }
    trimmed.to_owned()
}

fn estimate_badge_width(label: &str) -> i32 {
    let units: i32 = label
        .chars()
        .map(|c| if c.is_ascii() { 7 } else { 12 })
        .sum();
    (units + 16).clamp(38, 84)
}

fn short_window_name(name: &str) -> String {
    let trimmed = name.trim();
    let compact = if let Some((prefix, suffix)) = trimmed.split_once('·') {
        let p = prefix.trim();
        let s = suffix.trim();
        let short_p = match p.to_ascii_lowercase().as_str() {
            "claude and gpt models" => "Claude/GPT",
            "gemini models" => "Gemini",
            _ => p,
        };
        format!("{short_p} · {s}")
    } else {
        trimmed.to_owned()
    };
    let chars: Vec<char> = compact.chars().collect();
    if chars.len() <= 16 {
        compact
    } else {
        let head: String = chars[..15].iter().collect();
        format!("{}…", head.trim_end())
    }
}

fn compact_pace_summary(pace: &PaceInfo, zh: bool) -> (String, u32) {
    match pace.status.as_str() {
        "weekly_blocked" => (if zh { "周限受阻".into() } else { "Weekly cap".into() }, ROSE),
        "exhausted" => (if zh { "已耗尽".into() } else { "Depleted".into() }, ROSE),
        "warning" => {
            let text = pace
                .hours_to_empty
                .map(|hrs| {
                    if hrs < 1.0 {
                        let m = (hrs * 60.0).max(1.0);
                        if zh { format!("约 {m:.0}m 耗尽") } else { format!("~{m:.0}m to empty") }
                    } else if hrs < 48.0 {
                        if zh { format!("约 {hrs:.1}h 耗尽") } else { format!("~{hrs:.1}h to empty") }
                    } else {
                        let d = hrs / 24.0;
                        if zh { format!("约 {d:.1}d 耗尽") } else { format!("~{d:.1}d to empty") }
                    }
                })
                .unwrap_or_else(|| if zh { pace.label_zh.clone() } else { pace.label_en.clone() });
            (text, GOLD)
        }
        _ => {
            let text = pace
                .projected_remaining_percent
                .map(|rem| {
                    if zh { format!("重置时余 {rem:.0}%") } else { format!("~{rem:.0}% at reset") }
                })
                .unwrap_or_else(|| if zh { pace.label_zh.clone() } else { pace.label_en.clone() });
            (text, TEXT)
        }
    }
}

fn quota_ink(v: Option<f64>, accent: u32) -> u32 {
    match v {
        None => DIM,
        Some(n) if n <= 15. => ROSE,
        Some(n) if n <= 30. => GOLD,
        _ => accent,
    }
}

fn quota_percent(v: f64) -> String {
    let r1 = (v * 10.0).round() / 10.0;
    if (r1 - r1.round()).abs() < 0.0001 {
        format!("{:.0}%", r1.round())
    } else {
        format!("{r1:.1}%")
    }
}

fn reset_local(at: Option<DateTime<Utc>>) -> String {
    at.map(|t| t.with_timezone(&Local).format("%m/%d %H:%M").to_string()).unwrap_or_else(|| "—".into())
}

fn percent(v: Option<f64>) -> String {
    v.map(|n| format!("{n:.0}%")).unwrap_or_else(|| "—".into())
}

struct ResolvedWindowEstimate {
    observed_tokens: i64,
    span_percent: f64,
    capacity_tokens: Option<i64>,
    capacity_usd: Option<f64>,
    capacity_tokens_min: Option<i64>,
    capacity_tokens_max: Option<i64>,
    capacity_usd_min: Option<f64>,
    capacity_usd_max: Option<f64>,
    capacity_is_history: bool,
    preliminary: bool,
    multi_device_partial: bool,
    local_coverage_percent: Option<i32>,
    calibrated_cycles: i32,
    is_local: bool,
    avg_summary: Option<String>,
}

fn compact_calibration_model_label(model_key: &str, zh: bool) -> String {
    let trimmed = model_key.trim();
    if trimmed.is_empty() {
        return "—".into();
    }
    let (raw_base, tier) = match trimmed.split_once('@') {
        Some((b, t)) => (b.trim(), Some(t.trim()).filter(|s| !s.is_empty())),
        None => (trimmed, None),
    };
    let tail = raw_base.rsplit('/').next().unwrap_or(raw_base).trim();
    let low = tail.to_ascii_lowercase();
    let base = if let Some(pos) = low
        .find("-astra")
        .or_else(|| low.find("-sol"))
        .or_else(|| low.find("-luna"))
        .or_else(|| low.find("-terra"))
        .or_else(|| low.find("-spark"))
    {
        let fam_rest = &tail[pos + 1..];
        let mut chars = fam_rest.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
            None => tail.to_string(),
        }
    } else if let Some(rest) = low.strip_prefix("gpt-") {
        format!("GPT-{rest}")
    } else {
        tail.to_string()
    };
    match tier.map(str::to_ascii_lowercase).as_deref() {
        Some("priority") => format!("{base}{}", if zh { "·快" } else { "·fast" }),
        Some("flex") => format!("{base}·flex"),
        Some(other) if other != "standard" => format!("{base}·{other}"),
        _ => base,
    }
}

struct AvgModelRow<'a> {
    model: &'a str,
    cycles: i32,
    accounts: i32,
    avg_tokens: Option<i64>,
    med_tokens: Option<i64>,
    avg_usd: Option<f64>,
}

struct ResolvedAverages<'a> {
    plan_label: Option<&'a str>,
    use_plan_scope: bool,
    cycles: i32,
    accounts: i32,
    avg_usd: Option<f64>,
    med_usd: Option<f64>,
    acct_avg_usd: Option<f64>,
    acct_cycles: i32,
    models: Vec<AvgModelRow<'a>>,
}

fn resolve_calibrated_averages(est: &zgs_core::providers::QuotaTokenEstimate) -> Option<ResolvedAverages<'_>> {
    let acct_avg_usd = est.calibrated_average_usd.filter(|v| v.is_finite() && *v > 0.0);
    let acct_med_usd = est.median_capacity_usd.filter(|v| v.is_finite() && *v > 0.0);
    let acct_models: Vec<AvgModelRow<'_>> = est
        .model_estimates
        .iter()
        .filter(|m| m.calibrated_cycles > 0 && (m.average_capacity_tokens.is_some() || m.average_capacity_usd.is_some()))
        .map(|m| AvgModelRow {
            model: m.model.as_str(),
            cycles: m.calibrated_cycles,
            accounts: 1,
            avg_tokens: m.average_capacity_tokens.filter(|&v| v > 0),
            med_tokens: m.median_capacity_tokens.filter(|&v| v > 0),
            avg_usd: m.average_capacity_usd.filter(|v| v.is_finite() && *v > 0.0),
        })
        .collect();

    if let Some(pb) = est.plan_baseline.as_ref().filter(|p| p.cycles > 0) {
        let use_plan_scope = pb.accounts > 1 || pb.cycles > est.calibrated_cycles;
        let plan_models: Vec<AvgModelRow<'_>> = pb
            .models
            .iter()
            .filter(|m| m.cycles > 0 && (m.average_capacity_tokens.is_some() || m.average_capacity_usd.is_some()))
            .map(|m| AvgModelRow {
                model: m.model.as_str(),
                cycles: m.cycles,
                accounts: m.accounts,
                avg_tokens: m.average_capacity_tokens.filter(|&v| v > 0),
                med_tokens: m.median_capacity_tokens.filter(|&v| v > 0),
                avg_usd: m.average_capacity_usd.filter(|v| v.is_finite() && *v > 0.0),
            })
            .collect();
        let avg_usd = pb.average_capacity_usd.filter(|v| v.is_finite() && *v > 0.0);
        let med_usd = pb.median_capacity_usd.filter(|v| v.is_finite() && *v > 0.0);
        if avg_usd.is_some() || !plan_models.is_empty() {
            return Some(ResolvedAverages {
                plan_label: Some(pb.plan.as_str()),
                use_plan_scope,
                cycles: pb.cycles,
                accounts: pb.accounts,
                avg_usd,
                med_usd,
                acct_avg_usd,
                acct_cycles: est.calibrated_cycles,
                models: plan_models,
            });
        }
    }
    if est.calibrated_cycles > 0 && (acct_avg_usd.is_some() || !acct_models.is_empty()) {
        return Some(ResolvedAverages {
            plan_label: None,
            use_plan_scope: false,
            cycles: est.calibrated_cycles,
            accounts: 1,
            avg_usd: acct_avg_usd,
            med_usd: acct_med_usd,
            acct_avg_usd,
            acct_cycles: est.calibrated_cycles,
            models: acct_models,
        });
    }
    None
}

fn format_plan_title(plan: &str) -> String {
    let mut chars = plan.trim().chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn draw_quota_averages_band(
    c: &mut PreviewCard,
    ui: &PreviewState,
    est: &zgs_core::providers::QuotaTokenEstimate,
    tint: u32,
    zh: bool,
    line_y: i32,
    compact_band: bool,
) {
    let Some(avg) = resolve_calibrated_averages(est) else {
        return;
    };
    let (hdr_y, row_start_y, pill_h, row_step) = if compact_band {
        (line_y + 13, line_y + 25, 22, 26)
    } else {
        (line_y + 14, line_y + 29, 24, 30)
    };
    let pill_mid_off = pill_h / 2;
    c.line(320, line_y, 295);
    let hdr = if avg.use_plan_scope {
        let p = avg.plan_label.map(format_plan_title).unwrap_or_default();
        if zh {
            if p.is_empty() { "同档均值参考".into() } else { format!("同档均值 · {p}") }
        } else if p.is_empty() {
            "Plan avg baseline".into()
        } else {
            format!("{p} avg baseline")
        }
    } else if zh {
        "历史均值参考".into()
    } else {
        "Calibrated avg".into()
    };
    let scope_meta = if avg.use_plan_scope && avg.accounts > 1 {
        if zh {
            format!("{}轮 · {}号", avg.cycles, avg.accounts)
        } else {
            format!("{}c · {}a", avg.cycles, avg.accounts)
        }
    } else if zh {
        format!("{}轮校准", avg.cycles)
    } else {
        format!("{}c calibrated", avg.cycles)
    };
    c.text(Small, TEXT, 320, hdr_y, 180, hdr);
    c.text(Detail, DIM, 500, hdr_y, 115, scope_meta);

    let mut next_y = row_start_y;
    if let Some(usd) = avg.avg_usd {
        if ui.hit(320, next_y, 295, pill_h) {
            c.highlight(316, next_y - 2, 303, pill_h + 4, MINT);
            let med_s = avg
                .med_usd
                .map(|m| {
                    if zh {
                        format!("  ·  中位 ≈{}", fmt_usd_compact(m))
                    } else {
                        format!("  ·  med ≈{}", fmt_usd_compact(m))
                    }
                })
                .unwrap_or_default();
            let acct_s = if avg.use_plan_scope
                && avg.acct_cycles > 0
                && let Some(au) = avg.acct_avg_usd
            {
                if zh {
                    format!("  ·  本号均 ≈{} ({}轮)", fmt_usd_compact(au), avg.acct_cycles)
                } else {
                    format!("  ·  Acct avg ≈{} ({}c)", fmt_usd_compact(au), avg.acct_cycles)
                }
            } else {
                String::new()
            };
            let scope = if avg.accounts > 1 {
                if zh { format!("{}轮/{}号", avg.cycles, avg.accounts) } else { format!("{}c/{}a", avg.cycles, avg.accounts) }
            } else if zh {
                format!("{}轮", avg.cycles)
            } else {
                format!("{}c", avg.cycles)
            };
            let line = if zh {
                format!(
                    "跨模型 USD 均值 ≈{}{med_s}  ·  {scope}{acct_s}",
                    fmt_usd_compact(usd),
                )
            } else {
                format!(
                    "Cross-model USD avg ≈{}{med_s}  ·  {scope}{acct_s}",
                    fmt_usd_compact(usd),
                )
            };
            c.inspect("quota", MINT, line);
        }
        c.tile(320, next_y, 295, pill_h, 6, MINT, 14);
        c.text(
            Small,
            WHITE,
            329,
            next_y + pill_mid_off,
            138,
            format!("{} ≈{}", if zh { "USD 均" } else { "USD avg" }, fmt_usd_compact(usd)),
        );
        let right = match (avg.med_usd, avg.cycles > 1, zh) {
            (Some(med), true, true) => format!("中位 ≈{} · 跨模型", fmt_usd_compact(med)),
            (Some(med), true, false) => format!("med ≈{} · all", fmt_usd_compact(med)),
            (_, _, true) => format!("跨模型 · {}轮", avg.cycles),
            (_, _, false) => format!("all models · {}c", avg.cycles),
        };
        c.text(Detail, MINT, 466, next_y + pill_mid_off, 140, right);
        next_y += row_step;
    }

    if avg.models.is_empty() {
        c.tile(320, next_y, 295, pill_h, 6, WHITE, 8);
        c.text(
            Small,
            DIM,
            329,
            next_y + pill_mid_off,
            148,
            if zh { "分模型 Token 均值" } else { "Per-model tok avg" },
        );
        c.text(
            Detail,
            DIM,
            476,
            next_y + pill_mid_off,
            130,
            if zh { "待纯单模型样本" } else { "Awaiting pure span" },
        );
        return;
    }

    let inspect_model = |row: &AvgModelRow<'_>| -> String {
        let tok_s = row
            .avg_tokens
            .map(|t| format!("≈{}", fmt_tokens_short(t)))
            .unwrap_or_else(|| "—".into());
        let med_s = row
            .med_tokens
            .filter(|_| row.cycles > 1)
            .map(|m| {
                if zh {
                    format!("  ·  中位 ≈{}", fmt_tokens_short(m))
                } else {
                    format!("  ·  med ≈{}", fmt_tokens_short(m))
                }
            })
            .unwrap_or_default();
        let usd_s = row
            .avg_usd
            .map(|u| format!("  ·  ≈{}", fmt_usd_compact(u)))
            .unwrap_or_default();
        let scope = if row.accounts > 1 {
            if zh { format!("{}轮/{}号", row.cycles, row.accounts) } else { format!("{}c/{}a", row.cycles, row.accounts) }
        } else if zh {
            format!("{}轮", row.cycles)
        } else {
            format!("{}c", row.cycles)
        };
        if zh {
            format!("{} 纯桶均值 {tok_s}{med_s}{usd_s}  ·  {scope}", row.model)
        } else {
            format!("{} pure avg {tok_s}{med_s}{usd_s}  ·  {scope}", row.model)
        }
    };

    let format_model_label = |row: &AvgModelRow<'_>| -> String {
        let short_m = compact_calibration_model_label(row.model, zh);
        if let Some(tok) = row.avg_tokens {
            format!("{short_m} {} ≈{}", if zh { "均" } else { "avg" }, fmt_tokens_short(tok))
        } else if let Some(usd) = row.avg_usd {
            format!("{short_m} {} ≈{}", if zh { "均" } else { "avg" }, fmt_usd_compact(usd))
        } else {
            short_m
        }
    };

    // Compact 2-window layout with USD row already drawn: pair up to 2 models side-by-side on the single remaining line.
    if compact_band && avg.avg_usd.is_some() && avg.models.len() >= 2 {
        for (col_idx, row) in avg.models.iter().take(2).enumerate() {
            let cx = 320 + col_idx as i32 * 150;
            let cw = 145;
            if ui.hit(cx, next_y, cw, pill_h) {
                c.highlight(cx - 2, next_y - 2, cw + 4, pill_h + 4, tint);
                c.inspect("quota", tint, inspect_model(row));
            }
            c.tile(cx, next_y, cw, pill_h, 6, WHITE, 10);
            c.text(Small, WHITE, cx + 8, next_y + pill_mid_off, cw - 14, format_model_label(row));
        }
        return;
    }

    let max_rows = if compact_band {
        if avg.avg_usd.is_some() { 1 } else { 2 }
    } else if next_y <= row_start_y {
        3
    } else {
        2
    };
    for row in avg.models.iter().take(max_rows) {
        if ui.hit(320, next_y, 295, pill_h) {
            c.highlight(316, next_y - 2, 303, pill_h + 4, tint);
            c.inspect("quota", tint, inspect_model(row));
        }
        c.tile(320, next_y, 295, pill_h, 6, WHITE, 10);
        let left = format_model_label(row);
        let right = if let Some(med) = row.med_tokens.filter(|_| row.cycles > 1) {
            if zh {
                format!("中位 ≈{} · {}轮", fmt_tokens_short(med), row.cycles)
            } else {
                format!("med ≈{} · {}c", fmt_tokens_short(med), row.cycles)
            }
        } else if let Some(usd) = row.avg_usd.filter(|_| row.avg_tokens.is_some()) {
            if zh {
                format!("≈{} · {}轮", fmt_usd_compact(usd), row.cycles)
            } else {
                format!("≈{} · {}c", fmt_usd_compact(usd), row.cycles)
            }
        } else if zh {
            format!("{}轮纯样本", row.cycles)
        } else {
            format!("{}c pure", row.cycles)
        };
        c.text(Small, WHITE, 329, next_y + pill_mid_off, 152, left);
        c.text(Detail, TEXT, 480, next_y + pill_mid_off, 126, right);
        next_y += row_step;
    }
}

fn resolve_window_estimate(
    w: &QuotaWindow,
    zh: bool,
) -> Option<ResolvedWindowEstimate> {
    let est = w.token_estimate.as_ref()?;
    let cur_tok = est.current_capacity_tokens.filter(|&v| v > 0);
    let cur_usd = est
        .current_capacity_usd
        .filter(|v| v.is_finite() && *v > 0.0);
    let med_tok = est.median_capacity_tokens.filter(|&v| v > 0);
    let med_usd = est
        .median_capacity_usd
        .filter(|v| v.is_finite() && *v > 0.0);
    let has_cur = cur_tok.is_some() || cur_usd.is_some();
    let has_med = med_tok.is_some() || med_usd.is_some();
    // Match `QuotaTokenEstimate::effective_capacity()` / `preview_status()`:
    // a `multi_device_partial` current reading never overrides a clean calibrated historical median.
    let use_cur = has_cur && (!est.multi_device_partial || !has_med);
    let use_med = !use_cur && has_med;
    let avg_summary = resolve_calibrated_averages(est).and_then(|avg| {
        let mut parts: Vec<String> = Vec::new();
        if let Some(u) = avg.avg_usd {
            parts.push(format!("USD ≈{}", fmt_usd_compact(u)));
        }
        if let Some(top_m) = avg.models.first()
            && let Some(t) = top_m.avg_tokens
        {
            let short_m = compact_calibration_model_label(top_m.model, zh);
            parts.push(format!("{short_m} ≈{}", fmt_tokens_short(t)));
        }
        if parts.is_empty() {
            None
        } else {
            let unit = if zh { "轮" } else { "c" };
            Some(format!("{} ({}{unit})", parts.join(" / "), avg.cycles))
        }
    });
    Some(ResolvedWindowEstimate {
        observed_tokens: est.observed_tokens,
        span_percent: est.observed_span_percent,
        capacity_tokens: if use_cur { cur_tok } else if use_med { med_tok } else { None },
        capacity_usd: if use_cur { cur_usd } else if use_med { med_usd } else { None },
        capacity_tokens_min: use_cur.then(|| est.capacity_tokens_min.filter(|&v| v > 0)).flatten(),
        capacity_tokens_max: use_cur.then(|| est.capacity_tokens_max.filter(|&v| v > 0)).flatten(),
        capacity_usd_min: use_cur
            .then(|| est.capacity_usd_min.filter(|v| v.is_finite() && *v > 0.0))
            .flatten(),
        capacity_usd_max: use_cur
            .then(|| est.capacity_usd_max.filter(|v| v.is_finite() && *v > 0.0))
            .flatten(),
        capacity_is_history: use_med,
        preliminary: use_cur && est.preliminary,
        multi_device_partial: est.multi_device_partial,
        local_coverage_percent: est.local_coverage_percent,
        calibrated_cycles: est.calibrated_cycles,
        is_local: est.source == "jsonl-closed-bucket",
        avg_summary,
    })
}

fn fmt_grouped_int(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + usize::from(neg));
    if neg {
        out.push('-');
    }
    let rem = digits.len() % 3;
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (i % 3 == rem) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn fmt_usd_compact(v: f64) -> String {
    if !v.is_finite() || v <= 0.004 {
        return "—".into();
    }
    if v >= 10_000.0 {
        format!("${:.1}K", v / 1000.0)
    } else if v >= 100.0 {
        format!("${:.0}", v)
    } else {
        format!("${:.2}", v)
    }
}

fn format_estimate_pill(est: &ResolvedWindowEstimate, zh: bool) -> (String, String) {
    let left = if let Some(cap) = est.capacity_tokens {
        let lbl = match (est.capacity_is_history, est.multi_device_partial, est.preliminary, zh) {
            (true, _, _, true) => "历史满额",
            (true, _, _, false) => "Hist 100%",
            (false, true, _, true) => "本机估",
            (false, true, _, false) => "Local est.",
            (false, false, true, true) => "初估",
            (false, false, true, false) => "Prelim",
            (false, false, false, true) => "满额",
            (false, false, false, false) => "100% est.",
        };
        format!("{lbl} ≈{}", fmt_tokens_short(cap))
    } else if let Some(usd) = est.capacity_usd {
        let lbl = match (est.capacity_is_history, est.multi_device_partial, est.preliminary, zh) {
            (true, _, _, true) => "历史价值",
            (true, _, _, false) => "Hist val",
            (false, true, _, true) => "本机估",
            (false, true, _, false) => "Local est.",
            (false, false, true, true) => "初估价值",
            (false, false, true, false) => "Prelim",
            (false, false, false, true) => "满额价值",
            (false, false, false, false) => "100% val",
        };
        format!("{lbl} ≈{}", fmt_usd_compact(usd))
    } else {
        format!(
            "{} {}",
            if zh { "本期" } else { "Cycle" },
            fmt_tokens_short(est.observed_tokens)
        )
    };
    let multi_short = match (est.local_coverage_percent, zh) {
        (Some(cov), true) => format!("多端{cov}%"),
        (Some(cov), false) => format!("{cov}% loc"),
        (None, true) => "多端".into(),
        (None, false) => "Multi-dev".into(),
    };
    let multi_solo = match (est.local_coverage_percent, zh) {
        (Some(cov), true) => format!("多端{cov}%"),
        (Some(cov), false) => format!("{cov}% local"),
        (None, true) => "多端".into(),
        (None, false) => "Multi-dev".into(),
    };
    let right = if let Some(usd) = est.capacity_usd.filter(|_| est.capacity_tokens.is_some()) {
        let u = fmt_usd_compact(usd);
        if est.capacity_is_history {
            if est.multi_device_partial {
                if zh {
                    format!("≈{u} · 中位{}轮·多端", est.calibrated_cycles)
                } else {
                    format!("≈{u} · {}c·multi", est.calibrated_cycles)
                }
            } else if zh {
                format!("≈{u} · 中位{}轮", est.calibrated_cycles)
            } else {
                format!("≈{u} · med {}c", est.calibrated_cycles)
            }
        } else if est.multi_device_partial {
            format!("≈{u} · {multi_short}")
        } else if est.span_percent >= 1.0 {
            if zh {
                format!("≈{u} · 样本{:.0}%", est.span_percent)
            } else {
                format!("≈{u} · {:.0}%", est.span_percent)
            }
        } else {
            format!("≈{u}")
        }
    } else if est.capacity_tokens.is_some() || est.capacity_usd.is_some() {
        if est.capacity_is_history {
            if est.multi_device_partial {
                if zh {
                    format!("中位{}轮 · {multi_short}", est.calibrated_cycles)
                } else {
                    format!("{}c · {multi_short}", est.calibrated_cycles)
                }
            } else if zh {
                format!("中位 {} 轮", est.calibrated_cycles)
            } else {
                format!("{}c median", est.calibrated_cycles)
            }
        } else if est.multi_device_partial {
            multi_solo
        } else if est.span_percent >= 1.0 {
            if zh {
                format!("样本 {:.0}%", est.span_percent)
            } else {
                format!("{:.0}% sample", est.span_percent)
            }
        } else if zh {
            "本机估算".into()
        } else {
            "Local est.".into()
        }
    } else if est.multi_device_partial {
        multi_solo
    } else if est.span_percent >= 5.0 {
        if zh {
            format!("波动待稳 ({:.0}%)", est.span_percent)
        } else {
            format!("Volatile ({:.0}%)", est.span_percent)
        }
    } else if est.span_percent >= 1.0 {
        if zh {
            format!("闭区间 {:.0}%/5%", est.span_percent)
        } else {
            format!("{:.0}%/5% span", est.span_percent)
        }
    } else if zh {
        "样本不足 5%".into()
    } else {
        "<5% sample".into()
    };
    (left, right)
}

fn format_estimate_inspect(est: &ResolvedWindowEstimate, zh: bool) -> String {
    let usd_part = est
        .capacity_usd
        .map(|u| format!(" (≈{})", fmt_usd_compact(u)))
        .unwrap_or_default();
    let range_part = match (est.capacity_tokens_min, est.capacity_tokens_max) {
        (Some(lo), Some(hi)) => {
            let usd_range = match (est.capacity_usd_min, est.capacity_usd_max) {
                (Some(ulo), Some(uhi)) => {
                    format!(" / {}–{}", fmt_usd_compact(ulo), fmt_usd_compact(uhi))
                }
                _ => String::new(),
            };
            format!(
                "  ·  {} {}–{}{usd_range}",
                if zh { "范围" } else { "Range" },
                fmt_tokens_short(lo),
                fmt_tokens_short(hi)
            )
        }
        _ => match (est.capacity_usd_min, est.capacity_usd_max) {
            (Some(ulo), Some(uhi)) => format!(
                "  ·  {} {}–{}",
                if zh { "范围" } else { "Range" },
                fmt_usd_compact(ulo),
                fmt_usd_compact(uhi)
            ),
            _ => String::new(),
        },
    };
    let multi_note = if est.multi_device_partial {
        match (est.local_coverage_percent, zh) {
            (Some(cov), true) => format!("  ·  含多端并行(本机约占{cov}%，不入历史)"),
            (Some(cov), false) => format!("  ·  Multi-device (local ~{cov}%, not archived)"),
            (None, true) => "  ·  含多端并行(不入历史)".into(),
            (None, false) => "  ·  Multi-device (not archived)".into(),
        }
    } else {
        String::new()
    };
    let span_status = if est.span_percent >= 5.0 {
        if zh {
            format!("闭区间 {:.0}% 波动较大", est.span_percent)
        } else {
            format!("{:.0}% closed volatile", est.span_percent)
        }
    } else {
        format!("{:.0}%/5%", est.span_percent)
    };
    let span_kind = if est.is_local {
        if zh { "闭区间" } else { "closed" }
    } else if zh {
        "已观测"
    } else {
        "observed"
    };
    let primary = match (est.capacity_tokens, est.capacity_usd) {
        (Some(cap), _) => Some((true, format!("≈{}{usd_part}", fmt_tokens_short(cap)))),
        (None, Some(usd)) => Some((false, format!("≈{}", fmt_usd_compact(usd)))),
        (None, None) => None,
    };
    if let Some((has_tok, val_str)) = primary {
        if est.capacity_is_history {
            let tail = if est.multi_device_partial {
                multi_note
            } else {
                format!(" ({span_status})")
            };
            return if zh {
                let hdr = if has_tok { "历史中位满额" } else { "历史中位价值" };
                format!(
                    "{hdr} {val_str} ({}轮校准)  ·  本期 {} tok{tail}",
                    est.calibrated_cycles,
                    fmt_tokens_short(est.observed_tokens),
                )
            } else {
                format!(
                    "Hist median 100% {val_str} ({}c)  ·  Cycle {} tok{tail}",
                    est.calibrated_cycles,
                    fmt_tokens_short(est.observed_tokens),
                )
            };
        }
        if est.preliminary {
            return if zh {
                let hdr = if has_tok { "初估满额" } else { "初估满额价值" };
                format!(
                    "{hdr} {val_str}{range_part}  ·  {span_kind} {:.0}% (满15%入校准){multi_note}",
                    est.span_percent
                )
            } else {
                format!(
                    "Prelim 100% {val_str}{range_part}  ·  {:.0}% {span_kind} (archives at 15%){multi_note}",
                    est.span_percent
                )
            };
        }
        let span = if est.span_percent >= 1.0 || !has_tok {
            if zh {
                format!("{span_kind} {:.0}%", est.span_percent)
            } else {
                format!("{:.0}% {span_kind}", est.span_percent)
            }
        } else if est.is_local {
            if zh { "本机".into() } else { "local".into() }
        } else {
            String::new()
        };
        let hdr = match (has_tok, zh) {
            (true, true) => "满额估算",
            (true, false) => "100% est.",
            (false, true) => "满额价值",
            (false, false) => "100% val",
        };
        let avg_note = est
            .avg_summary
            .as_deref()
            .map(|s| format!("  ·  {} {s}", if zh { "均值" } else { "Avg" }))
            .unwrap_or_default();
        return format!("{hdr} {val_str}{range_part}  ·  {span}{multi_note}{avg_note}");
    }
    if est.span_percent >= 5.0 {
        if zh {
            format!(
                "本期已观测 {} tok  ·  {span_kind} {:.0}% 波动较大，待稳定后校准{multi_note}",
                fmt_tokens_short(est.observed_tokens),
                est.span_percent
            )
        } else {
            format!(
                "Observed {} tok  ·  {:.0}% {span_kind} volatile (awaiting steady span){multi_note}",
                fmt_tokens_short(est.observed_tokens),
                est.span_percent
            )
        }
    } else if zh {
        format!(
            "本期已观测 {} tok  ·  {span_kind} {:.0}%/5%，待校准满额{multi_note}",
            fmt_tokens_short(est.observed_tokens),
            est.span_percent
        )
    } else {
        format!(
            "Observed {} tok  ·  {:.0}%/5% {span_kind} span (pending calibration){multi_note}",
            fmt_tokens_short(est.observed_tokens),
            est.span_percent
        )
    }
}
fn network_summary(s: &SystemMetricsSnapshot, zh: bool) -> String {
    format!(
        "{}     ↓ {}     ↑ {}",
        if zh { "本机网络" } else { "Network" },
        speed(s.net_rx_bps),
        speed(s.net_tx_bps)
    )
}

fn estimate_small_text_width(s: &str) -> i32 {
    let px: f32 = s
        .chars()
        .map(|c| match c {
            ' ' | '.' | '-' | '·' => 3.8,
            'i' | 'l' | 'I' | 't' | 'f' | 'r' | 'j' => 4.4,
            'm' | 'w' | 'M' | 'W' => 9.6,
            'A'..='Z' => 7.6,
            'a'..='z' | '0'..='9' => 6.4,
            '×' | '+' => 7.4,
            c if c.is_ascii() => 6.4,
            _ => 11.8,
        })
        .sum();
    px.ceil() as i32
}

fn pending_providers_tag(
    m: &ActiveModelCount,
    providers: &[ProviderRateShare],
) -> String {
    let mut by_prov: Vec<(&str, usize)> = providers
        .iter()
        .filter_map(|p| {
            let cnt: usize = p
                .active_models
                .iter()
                .filter(|pm| pm.pending)
                .map(|pm| pm.count)
                .sum();
            (cnt > 0).then_some((provider_display_name(&p.provider_id), cnt))
        })
        .collect();
    if by_prov.is_empty() && !m.provider_id.is_empty() {
        by_prov.push((provider_display_name(&m.provider_id), m.count));
    }
    if by_prov.len() == 1 {
        by_prov[0].0.to_string()
    } else {
        by_prov.sort_by_key(|&(_, cnt)| std::cmp::Reverse(cnt));
        by_prov
            .into_iter()
            .map(|(name, cnt)| format!("{name} {cnt}"))
            .collect::<Vec<_>>()
            .join("/")
    }
}

fn format_active_models_inspect(
    models: &[ActiveModelCount],
    providers: &[ProviderRateShare],
    zh: bool,
) -> String {
    if models.is_empty() {
        return if zh {
            "当前无进行中的生成或工具会话".into()
        } else {
            "No generating or tool sessions in progress".into()
        };
    }
    let total: usize = models.iter().map(|m| m.count).sum();
    let parts: Vec<String> = models
        .iter()
        .map(|m| {
            if m.pending {
                let name = if zh { "待识别" } else { "Pending" };
                let prov = pending_providers_tag(m, providers);
                let detail = if m.tools > 0 && m.generating > 0 {
                    if zh {
                        format!("生成{}/工具{}", m.generating, m.tools)
                    } else {
                        format!("{} gen/{} tools", m.generating, m.tools)
                    }
                } else if m.tools > 0 {
                    if zh { "工具".into() } else { "tools".into() }
                } else {
                    String::new()
                };
                match (prov.is_empty(), detail.is_empty()) {
                    (true, true) => format!("{name} ×{}", m.count),
                    (false, true) => format!("{name} ×{} ({prov})", m.count),
                    (true, false) => format!("{name} ×{} ({detail})", m.count),
                    (false, false) => {
                        let sep = if zh { "·" } else { " · " };
                        format!("{name} ×{} ({prov}{sep}{detail})", m.count)
                    }
                }
            } else if m.tools > 0 && m.generating > 0 {
                if zh {
                    format!("{} ×{} (生成{}/工具{})", m.label, m.count, m.generating, m.tools)
                } else {
                    format!("{} ×{} ({} gen/{} tools)", m.label, m.count, m.generating, m.tools)
                }
            } else if m.tools > 0 {
                if zh {
                    format!("{} ×{} (工具)", m.label, m.count)
                } else {
                    format!("{} ×{} (tools)", m.label, m.count)
                }
            } else {
                format!("{} ×{}", m.label, m.count)
            }
        })
        .collect();
    if zh {
        format!("进行中模型 ({total})   ·   {}", parts.join("    "))
    } else {
        format!("Active models ({total})   ·   {}", parts.join("    "))
    }
}

fn render_active_model_pills(
    c: &mut PreviewCard,
    models: &[ActiveModelCount],
    provider_name: Option<&str>,
    zh: bool,
) {
    const LEFT: i32 = 21;
    const RIGHT: i32 = 278;
    const TOP: i32 = 126;
    const HEIGHT: i32 = 20;
    const CENTER_Y: i32 = 136;
    const GAP: i32 = 5;

    if models.is_empty() {
        c.tile(LEFT, TOP, RIGHT - LEFT, HEIGHT, 6, WHITE, 10);
        c.tile(LEFT + 7, CENTER_Y - 2, 4, 4, 2, DIM, 140);
        let empty = match (provider_name, zh) {
            (Some(name), true) => format!("{name} 进行中模型  ·  暂无"),
            (Some(name), false) => format!("{name} active models  ·  None"),
            (None, true) => "进行中模型  ·  暂无".into(),
            (None, false) => "Active models  ·  None".into(),
        };
        c.text(Small, DIM, LEFT + 16, CENTER_Y, RIGHT - LEFT - 22, empty);
        return;
    }

    let mut x = LEFT;
    let mut shown = 0usize;
    for (idx, m) in models.iter().enumerate() {
        let display_name = if m.pending {
            if zh { "待识别" } else { "Pending" }
        } else {
            m.label.as_str()
        };
        let label = format!("{display_name} ×{}", m.count);
        let text_w = estimate_small_text_width(&label);
        let rem_after = models.len() - idx - 1;
        let overflow_reserve = if rem_after > 0 {
            GAP + (estimate_small_text_width(&format!("+{rem_after}")) + 14).max(26)
        } else {
            0
        };
        let avail = RIGHT - x - overflow_reserve;
        let ideal_w = (text_w + 19).max(38);
        if idx > 0 && ideal_w > avail {
            break;
        }
        let pw = if idx == 0 { ideal_w.min(avail.max(38)) } else { ideal_w };
        if m.pending {
            c.tile(x, TOP, pw, HEIGHT, 6, WHITE, 14);
            c.tile(x + 6, CENTER_Y - 2, 4, 4, 2, DIM, 190);
            c.text(Small, DIM, x + 13, CENTER_Y, (pw - 14).max(8), label);
        } else {
            let col = accent(&m.provider_id);
            c.tile(x, TOP, pw, HEIGHT, 6, col, 26);
            c.tile(x + 6, CENTER_Y - 2, 4, 4, 2, col, 255);
            c.text(Small, WHITE, x + 13, CENTER_Y, (pw - 14).max(8), label);
        }
        x += pw + GAP;
        shown += 1;
    }
    let hidden = models.len().saturating_sub(shown);
    if hidden > 0 {
        let more = format!("+{hidden}");
        let mw = (estimate_small_text_width(&more) + 14).max(26).min((RIGHT - x).max(22));
        if x + mw <= RIGHT {
            c.tile(x, TOP, mw, HEIGHT, 6, WHITE, 18);
            c.text(Small, DIM, x + 7, CENTER_Y, (mw - 10).max(8), more);
        }
    }
}

unsafe fn draw_curve(
    factory: &ID2D1Factory,
    rt: &ID2D1DCRenderTarget,
    values: &[i32],
    cursor: Option<usize>,
) -> windows::core::Result<()> {
    if values.len() < 2 {
        return Ok(());
    }
    unsafe {
        let max = values.iter().copied().max().unwrap_or(0).max(10) as f32;
        let point = |i: usize| Vector2 {
            X: 31. + i as f32 * 235. / (values.len() - 1) as f32,
            Y: 221. - (values[i] as f32 / max) * 38.,
        };
        let area = factory.CreatePathGeometry()?;
        let path = area.Open()?;
        path.BeginFigure(Vector2 { X: 31., Y: 221. }, D2D1_FIGURE_BEGIN_FILLED);
        for i in 0..values.len() {
            path.AddLine(point(i));
        }
        path.AddLine(Vector2 { X: 266., Y: 221. });
        path.EndFigure(D2D1_FIGURE_END_CLOSED);
        path.Close()?;
        let stops = [
            D2D1_GRADIENT_STOP { position: 0., color: ink(MINT, 80) },
            D2D1_GRADIENT_STOP { position: 1., color: ink(MINT, 4) },
        ];
        let gradient = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let brush = rt.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2 { X: 31., Y: 183. },
                endPoint: Vector2 { X: 31., Y: 221. },
            },
            None,
            &gradient,
        )?;
        rt.FillGeometry(&area, &brush, None);
        let stroke = rt.CreateSolidColorBrush(&ink(MINT, 255), None)?;
        for i in 1..values.len() {
            rt.DrawLine(point(i - 1), point(i), &stroke, 1.7, None);
        }
        let tip = point(cursor.unwrap_or(values.len() - 1));
        if cursor.is_some() {
            stroke.SetColor(&ink(WHITE, 180));
            rt.DrawLine(Vector2 { X: tip.X, Y: 179. }, Vector2 { X: tip.X, Y: 223. }, &stroke, 1., None);
            rt.FillEllipse(&D2D1_ELLIPSE { point: tip, radiusX: 5., radiusY: 5. }, &stroke);
            stroke.SetColor(&ink(MINT, 255));
        }
        rt.FillEllipse(&D2D1_ELLIPSE { point: tip, radiusX: 3., radiusY: 3. }, &stroke);
        Ok(())
    }
}

pub(crate) fn format_subscription_period_text(
    end: DateTime<Utc>,
    now: DateTime<Utc>,
    billing_start: Option<DateTime<Utc>>,
    is_manual_sub: bool,
    is_auto_cycle: bool,
    zh: bool,
) -> String {
    let end_local = end.with_timezone(&Local);
    let now_local = now.with_timezone(&Local);
    let date = end_local.format("%Y/%m/%d").to_string();
    let delta = end - now;
    if let Some(from) = billing_start {
        return format!(
            "{} – {}",
            from.with_timezone(&Local).format("%m/%d"),
            end_local.format("%m/%d")
        );
    }
    if delta <= chrono::Duration::zero() {
        return format!("{date}  ·  {}", if zh { "已结束" } else { "Ended" });
    }
    let cal_days = (end_local.date_naive() - now_local.date_naive()).num_days();
    if is_manual_sub && cal_days <= 0 {
        let today = if !zh {
            "Today"
        } else if is_auto_cycle {
            "今日续费"
        } else {
            "今日到期"
        };
        return format!("{date}  ·  {today}");
    }
    if !is_manual_sub && (delta < chrono::Duration::hours(24) || cal_days <= 0) {
        let mins = delta.num_minutes().max(1);
        return format!("{date}  ·  {}h {}m", mins / 60, mins % 60);
    }
    if zh {
        format!("{date}  ·  余 {cal_days} 天")
    } else {
        format!("{date}  ·  {cal_days}d left")
    }
}
