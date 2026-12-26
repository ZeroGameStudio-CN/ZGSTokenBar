//! Cache invalidation and the Direct2D pass consume the same formatted frame.
use super::*;
use serde_json::Value;
use std::hash::{Hash, Hasher};
use zgs_core::rate::{provider_display_name, round_1dp};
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

#[derive(Hash, Clone, Copy)]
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

#[derive(Hash)]
enum Item {
    Text(Font, u32, i32, i32, i32, String),
    Tile(i32, i32, i32, i32, i32, u32, u8),
    Icon(i32, i32, i32, String),
    Chart(Vec<i32>, Option<usize>),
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
}

impl PreviewState {
    pub fn select(&mut self, target: PreviewTarget, click: bool) -> bool {
        if self.pinned && !click {
            return false;
        }
        let same = self.target.as_ref() == Some(&target);
        self.pinned = click && !(same && self.pinned);
        if !same {
            self.offset = 0;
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

    pub fn scroll(&mut self, steps: isize, len: usize) -> bool {
        if self.target != Some(PreviewTarget::Rate) {
            return false;
        }
        let old = self.offset;
        self.offset = old.saturating_add_signed(steps).min(len.saturating_sub(4));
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

#[derive(Hash)]
pub(crate) struct PreviewCard(Vec<Item>, &'static str);

impl PreviewCard {
    pub(super) fn signature(&self, w: u32, h: u32, dpi: u32, palette: &str) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (w, h, dpi, palette, self).hash(&mut hasher);
        hasher.finish()
    }

    fn text(&mut self, font: Font, color: u32, x: i32, y: i32, width: i32, text: impl Into<String>) {
        self.0.push(Item::Text(font, color, x, y, width, text.into()));
    }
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
    fn shell(
        ui: &PreviewState,
        zh: bool,
        title: &str,
        subtitle: &str,
        status: &str,
        color: u32,
        footer: &str,
    ) -> Self {
        let mut c = Self(Vec::with_capacity(150), "overview");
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
            (true, true) => "已固定 · 再点取消固定",
            (false, true) => "悬停看详情 · 单击固定",
            (true, false) => "Pinned · Click to unpin",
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

    pub(super) unsafe fn draw(&self, renderer: &PreviewRenderer, rt: &ID2D1DCRenderTarget) {
        unsafe {
            for item in &self.0 {
                match item {
                    Item::Text(face, color, x, y, w, s) => {
                        let (fmt, half) = match face {
                            Title => (&renderer.font_title, 13),
                            Hero => (&renderer.font_hero, 23),
                            Body => (&renderer.font_row, 11),
                            Right => (&renderer.font_row_r, 11),
                            Small => (&renderer.font_small, 10),
                            Detail => (&renderer.font_detail, 10),
                            Number => (&renderer.font_number, 15),
                        };
                        draw_text(
                            rt,
                            s,
                            fmt,
                            D2D_RECT_F {
                                left: *x as f32,
                                top: (y - half) as f32,
                                right: (x + w) as f32,
                                bottom: (y + half) as f32,
                            },
                            ink(*color, 255),
                        );
                    }
                    Item::Tile(x, y, w, h, r, color, alpha) => {
                        if let Ok(brush) = rt.CreateSolidColorBrush(&ink(*color, *alpha), None) {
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
            .find_map(|(i, p)| ui.hit(14, 257 + i as i32 * 30, 273, 30).then_some(*p));
        let active = rate.total_tok_s.is_some_and(|v| v >= 0.05);
        let start = ui.offset.min(turns.len().saturating_sub(4));
        let subtitle = if let Some(p) = selected {
            if zh {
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
        if let Some(p) = selected {
            c.icon(&p.provider_id, 246, 78, 25);
            c.inspect("provider", accent(&p.provider_id), if zh {
                format!("{}   ·   占全局 {:.1}%     生成中 {}     工具中 {}     已确认 {:.1}     在途 ≈{:.1}",
                    p.display_name,p.share_percent,p.generating,p.tools,round_1dp(confirmed),round_1dp(estimate))
            } else {
                format!("{}   ·   {:.1}% of total     Generating {}     Tools {}     Recorded {:.1}     Est. {:.1}",
                    p.display_name,p.share_percent,p.generating,p.tools,round_1dp(confirmed),round_1dp(estimate))
            });
        } else if ui.hit(14, 64, 272, 74) {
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
        c.text(Hero, WHITE, 21, 91, 177, number);
        let unit_x = (number.len() as i32 * 20 + 30 - if number.contains('.') { 10 } else { 0 }).min(202);
        c.text(Body, DIM, unit_x, 98, 65, unit);
        c.text(
            Small,
            MINT,
            22,
            124,
            124,
            format!("{} {:.1}", if zh { "已确认" } else { "Recorded" }, round_1dp(confirmed)),
        );
        c.text(
            Detail,
            BLUE,
            146,
            124,
            131,
            format!("{} ≈{:.1}", if zh { "在途" } else { "Live" }, round_1dp(estimate)),
        );
        c.tile(21, 142, 257, 81, 9, BLUE, 13);
        let cursor = ui.pointer.filter(|_| ui.hit(21, 142, 257, 81) && series.len() >= 2).map(|(x, _)| {
            (((x - 31).clamp(0, 235) as f64 / 235.) * (series.len() - 1) as f64).round() as usize
        });
        if let Some(i) = cursor {
            let age = series.len() - 1 - i;
            let ts = rate.captured_at - chrono::Duration::seconds(age as i64);
            let stamp = ts.with_timezone(&Local).format("%H:%M:%S");
            let v = round_1dp(series[i]);
            c.text(Body, MINT, 31, 157, 140, format!("{v:.1} tok/s"));
            c.text(Detail, WHITE, 180, 157, 85, stamp.to_string());
            c.inspect(
                "history",
                MINT,
                if zh {
                    format!("{stamp}   ·   {age} 秒前的 30 秒均速    {v:.1} tok/s")
                } else {
                    format!("{stamp}   ·   30s average {age}s ago    {v:.1} tok/s")
                },
            );
        } else {
            c.text(Small, DIM, 31, 157, 166, format_rate_peak_label(peak, zh));
            let last = selected.map_or(rate.latest_response_at, |p| p.latest_at);
            let age = last.map(|at| (rate.captured_at - at).num_seconds().max(0));
            c.text(
                Detail,
                DIM,
                198,
                157,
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
        let mut rows = turns
            .iter()
            .filter(|t| selected.is_none_or(|p| t.provider_id == p.provider_id))
            .skip(if selected.is_some() { 0 } else { start })
            .take(4)
            .peekable();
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
            c.text(Small, DIM, 348, y + 17, 188, format!("{model}{effort}"));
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
        for i in 0..84 {
            let value = days.get(i).map_or(0, |d| d.total.max(0));
            let alpha = if value > 0 { 45 + (210.0 * (value as f64 / max as f64).sqrt()) as u8 } else { 20 };
            let j = 83 - i as i32;
            let (x, y) = (321 + j / 7 * 9, 316 + j % 7 * 8);
            if let Some(day) = days.get(i).filter(|_| ui.hit(x - 1, y - 1, 9, 8)) {
                c.tile(x - 1, y - 1, 9, 8, 2, WHITE, 255);
                let parts = day
                    .by_provider
                    .iter()
                    .filter(|(_, n)| **n > 0)
                    .map(|(id, n)| format!("{} {}", provider_display_name(id), fmt_tokens_short(*n)))
                    .collect::<Vec<_>>()
                    .join("     ");
                c.inspect("day", MINT, format!("{}   ·   {} tokens      {}", day.date, day.total, parts));
            }
            c.tile(x, y, 7, 6, 1, MINT, alpha);
        }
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
                        format!("{label}    {n} tokens     ·     近 12 周周均 {avg}")
                    } else {
                        format!("{label}    {n} tokens     ·     12-week average {avg}")
                    },
                );
            }
            c.text(Small, DIM, 448, y, 76, label);
            c.text(Right, if i == 0 { MINT } else { WHITE }, 525, y, 91, fmt_tokens_short(n));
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
        c.text(Body, WHITE, 320, 81, 155, if zh { "资源占用前五" } else { "Top processes" });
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
            if ui.hit(x, 69, 62, 26) || ui.hit(14, 66 + row * 64, 272, 61) {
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
        for (i, p) in processes.into_iter().take(5).enumerate() {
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

    pub(crate) fn quota(r: &DockRingItem, ui: &PreviewState, zh: bool) -> Self {
        let now = Utc::now();
        let color = if r.has_error || r.weekly_blocked {
            ROSE
        } else if r.pace_warning {
            GOLD
        } else {
            accent(&r.provider)
        };
        let age = r
            .captured_at
            .map(|at| at.with_timezone(&Local).format("%H:%M").to_string())
            .unwrap_or_else(|| "—".into());
        let mut c = Self::shell(
            ui,
            zh,
            if zh { "账户额度" } else { "Account quota" },
            &format!("{}  {age}", if zh { "上次更新" } else { "Updated" }),
            match (r.has_error, r.weekly_blocked, r.in_use, zh) {
                (true, _, _, true) => "更新异常",
                (true, _, _, false) => "Error",
                (_, true, _, true) => "周限额",
                (_, true, _, false) => "Weekly limit",
                (_, _, true, true) => "使用中",
                (_, _, true, false) => "In use",
                (_, _, _, true) => "备用",
                _ => "Standby",
            },
            color,
            &if let Some(err) = &r.error {
                err.clone()
            } else if let Some(cards) = &r.reset_cards {
                if zh {
                    format!("可用重置卡   {} 张", cards.available_count)
                } else {
                    format!("{} reset cards available", cards.available_count)
                }
            } else if zh {
                "悬停查看各窗口的额度与重置时间".into()
            } else {
                "Hover a window to inspect quota and reset times".into()
            },
        );
        c.split();
        c.icon(&r.provider, 23, 80, 34);
        c.text(Title, WHITE, 69, 86, 204, &r.label);
        c.text(Small, DIM, 69, 107, 205, r.badge.as_deref().unwrap_or(&r.provider));
        c.text(Small, TEXT, 23, 142, 253, r.account_hint.as_deref().unwrap_or("—"));
        let rows = r.windows.len().clamp(3, 5) as i32;
        let selected = r
            .windows
            .iter()
            .take(5)
            .enumerate()
            .find(|(i, _)| ui.hit(310, 99 + *i as i32 * (280 / rows), 312, 280 / rows));
        let selected_window = selected.map(|(_, w)| w);
        let left = selected_window.map_or(r.remaining_percent, |w| w.remaining_percent());
        let color = match left {
            Some(n) if n <= 15. => ROSE,
            Some(n) if n <= 30. => GOLD,
            _ => color,
        };
        c.tile(21, 169, 257, 132, 11, color, 14);
        c.text(
            Small,
            DIM,
            36,
            191,
            222,
            if let Some(w) = selected_window {
                w.label.as_str()
            } else if r.balance_text.is_some() && r.remaining_percent.is_none() {
                if zh { "可用余额" } else { "Balance" }
            } else if zh {
                "主要窗口剩余"
            } else {
                "Primary remaining"
            },
        );
        let remaining = if selected_window.is_some_and(|w| w.unlimited) {
            "∞".to_owned()
        } else {
            left.map(|v| format!("{v:.0}%"))
                .or_else(|| r.balance_text.clone().filter(|_| selected.is_none()))
                .unwrap_or_else(|| "—".into())
        };
        c.text(Hero, color, 35, 229, 225, remaining);
        c.bar(36, 259, 226, 6, left, color);
        if let Some(w) = selected_window {
            let used = percent(w.used_percent);
            c.text(Small, TEXT, 36, 282, 225, if zh { format!("已用 {used}") } else { format!("Used {used}") });
        } else if let Some(expected) = r.expected_remaining_percent {
            c.tile(36 + (expected.clamp(0., 100.) * 2.25).round() as i32, 256, 2, 12, 1, WHITE, 255);
            c.text(
                Small,
                TEXT,
                36,
                282,
                225,
                if zh {
                    format!("按时间进度应余 {expected:.0}%")
                } else {
                    format!("Expected remaining {expected:.0}%")
                },
            );
        }
        if let Some(w) = selected_window.or_else(|| {
            r.windows.iter().filter(|w| w.resets_at.is_some_and(|t| t > now)).min_by_key(|w| w.resets_at)
        }) {
            c.text(
                Small,
                DIM,
                23,
                332,
                250,
                match (zh, selected.is_some()) {
                    (true, true) => "所选窗口重置",
                    (false, true) => "Selected reset",
                    (true, false) => "下次重置",
                    _ => "Next reset",
                },
            );
            c.text(Body, WHITE, 23, 355, 160, &w.label);
            c.text(Right, color, 185, 355, 90, fmt_reset_short(w.resets_at, now, zh));
        } else if let Some(balance) = &r.balance_text {
            c.text(Body, TEXT, 23, 342, 251, balance);
        }
        c.text(Body, WHITE, 320, 81, 155, if zh { "配额窗口" } else { "Quota windows" });
        c.text(Detail, DIM, 483, 81, 132, if zh { "剩余 / 重置时间" } else { "Left / resets" });
        if r.windows.is_empty() {
            c.text(
                Body,
                if r.has_error { ROSE } else { DIM },
                320,
                147,
                295,
                r.error.as_deref().unwrap_or(if zh {
                    "暂无窗口额度数据"
                } else {
                    "No quota data available"
                }),
            );
        }
        for (i, w) in r.windows.iter().take(5).enumerate() {
            let y = 113 + i as i32 * (280 / rows);
            let rem = w.remaining_percent();
            let tint = match rem {
                Some(x) if x <= 15. => ROSE,
                Some(x) if x <= 30. => GOLD,
                _ => accent(&r.provider),
            };
            if selected.is_some_and(|(idx, _)| idx == i) {
                c.highlight(310, y - 13, 312, 280 / rows - 3, tint);
                let reset = w
                    .resets_at
                    .map(|at| at.with_timezone(&Local).format("%Y/%m/%d %H:%M").to_string())
                    .unwrap_or_else(|| "—".into());
                let prior = w
                    .previous_reset
                    .as_ref()
                    .map(|p| format!("     {} {:.1}%", if zh { "上轮余" } else { "Prev" }, p.remaining_percent))
                    .unwrap_or_default();
                c.inspect(
                    "quota",
                    tint,
                    format!("{}     ·     {} {reset}{prior}", w.label, if zh { "重置" } else { "Resets" }),
                );
            }
            c.text(Body, WHITE, 320, y, 211, &w.label);
            c.text(Right, tint, 533, y, 82, if w.unlimited { "∞".into() } else { percent(rem) });
            c.bar(320, y + 14, 295, 6, rem, tint);
            let reset = w
                .resets_at
                .map(|at| at.with_timezone(&Local).format("%m/%d %H:%M").to_string())
                .unwrap_or_else(|| "—".into());
            c.text(Small, DIM, 320, y + 35, 141, reset);
            c.text(Detail, TEXT, 463, y + 35, 152, fmt_reset_short(w.resets_at, now, zh));
            if rows < 5 {
                let mut hints = Vec::new();
                if let Some(pace) = &w.pace {
                    hints.push(if zh { pace.label_zh.clone() } else { pace.label_en.clone() });
                } else if let Some(h) = &w.pace_hint {
                    hints.push(h.clone())
                }
                if let Some(pr) = &w.previous_reset {
                    hints.push(format!("{} {:.0}%", if zh { "上轮余" } else { "Prev" }, pr.remaining_percent));
                }
                if hints.is_empty() && rows == 3 {
                    if let Some(used) = w.used_percent {
                        hints.push(format!("{} {:.0}%", if zh { "已用" } else { "Used" }, used));
                    }
                }
                c.text(
                    Small,
                    if w.pace.as_ref().is_some_and(|p| p.status != "safe") { GOLD } else { DIM },
                    320,
                    y + 53,
                    295,
                    hints.join("  ·  "),
                );
            }
        }
        c
    }

    pub(crate) fn router(r: &RouterOverview, scope: &str, ui: &PreviewState, zh: bool) -> Self {
        let date = Local::now().format("%Y-%m-%d").to_string();
        let now = Utc::now().timestamp() as f64;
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
            &if r.attention {
                if zh { "有任务需要处理".into() } else { "Attention required".into() }
            } else {
                format!("{}   {}", if zh { "项目" } else { "Projects" }, r.projects.len())
            },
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
            c.text(Body, DIM, 28, 211, 565, r.error.as_deref().unwrap_or("127.0.0.1:18761"));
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
        let list = |field: &str| {
            r.verify_overview
                .as_ref()
                .and_then(|v| v.get(field))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        let mut slots: Vec<_> = list("slots").iter().collect();
        slots.sort_by_key(|v| matches!(v["state"].as_str(), Some("idle" | "offline")));
        let active = list("active");
        let queue = list("queued");
        let jobs = r.active_views.iter().filter_map(|v| direct_view_active_request(v).map(|a| (v, a)));
        let mut y = 82;
        let mut row = |left: String, right: String, col: u32, header: bool| {
            if header && y > 82 {
                y += 8;
                c.line(320, y - 17, 295);
            }
            if y <= 373 {
                if !header && ui.hit(310, y - 12, 312, 25) {
                    c.highlight(310, y - 12, 312, 24, col);
                    c.inspect("task", col, join_label(&left, &right));
                }
                c.text(Body, if header { WHITE } else { TEXT }, 320, y, 218, left);
                c.text(Detail, col, 539, y, 77, right);
                y += 25;
            }
        };
        let mut jobs = jobs.peekable();
        let has_runs = jobs.peek().is_some();
        let has_queue = !queue.is_empty() || !r.direct_queued.is_empty();
        if has_runs {
            row(if zh { "正在执行" } else { "Running" }.into(), String::new(), DIM, true);
            for (v, a) in jobs.take(2) {
                let label = join_task(v, a);
                let duration =
                    a["elapsedSeconds"].as_f64().map(fmt_elapsed_short).unwrap_or_else(|| elapsed(a, now));
                row(label, duration, MINT, false);
            }
        }
        if !slots.is_empty() {
            let budget = if has_queue && has_runs { 4 } else { 6 };
            row(
                if zh { "验证槽位" } else { "Verify slots" }.into(),
                format!("{} / {}", slots.len().min(budget), slots.len()),
                DIM,
                true,
            );
            for v in slots.iter().take(budget) {
                let state = v["state"].as_str().unwrap_or("idle");
                let running = active.iter().find(|a| v["slotId"].is_string() && a["slotId"] == v["slotId"]);
                let label = field(v, &["displayLabel", "slotId"]);
                let hint = running
                    .map(|a| field(a, &["displayName", "sourceTaskId", "phase"]))
                    .or_else(|| v.pointer("/pkgAffinity/taskId").and_then(Value::as_str))
                    .unwrap_or("");
                let (text, col) = match state {
                    "dirty_blocked" => (if zh { "阻塞" } else { "Blocked" }.into(), ROSE),
                    "offline" => (if zh { "离线" } else { "Offline" }.into(), DIM),
                    "cleanup" | "reclaiming" => (if zh { "清理中" } else { "Cleanup" }.into(), GOLD),
                    "idle" if running.is_none() => (if zh { "空闲" } else { "Idle" }.into(), DIM),
                    _ => {
                        let d = elapsed(running.unwrap_or(v), now);
                        (if d.is_empty() { state.to_string() } else { d }, MINT)
                    }
                };
                row(join_label(label, hint), text, col, false);
            }
        }
        if has_queue {
            row(
                if zh { "等待队列" } else { "Queued" }.into(),
                format!("{}", queue.len() + r.direct_queued.len()),
                DIM,
                true,
            );
            for q in queue.iter().chain(&r.direct_queued).take(4) {
                let d = elapsed(q, now);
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
                );
            }
        }
        if !has_runs && !has_queue && slots.is_empty() {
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
fn elapsed(value: &Value, now: f64) -> String {
    ["startedAt", "leasedAt", "createdAt", "updatedAt"]
        .iter()
        .find_map(|key| {
            let val = value.get(*key)?;
            val.as_f64()
                .map(|n| if n > 1e12 { n / 1000. } else { n })
                .or_else(|| DateTime::parse_from_rfc3339(val.as_str()?).ok().map(|t| t.timestamp() as f64))
        })
        .map(|t| fmt_elapsed_short(now - t))
        .unwrap_or_default()
}
fn speed(v: Option<f64>) -> String {
    v.map(|n| format!("{}/s", fmt_bytes_short(n))).unwrap_or_else(|| "—".into())
}
fn percent(v: Option<f64>) -> String {
    v.map(|n| format!("{n:.0}%")).unwrap_or_else(|| "—".into())
}
fn network_summary(s: &SystemMetricsSnapshot, zh: bool) -> String {
    format!(
        "{}     ↓ {}     ↑ {}",
        if zh { "本机网络" } else { "Network" },
        speed(s.net_rx_bps),
        speed(s.net_tx_bps)
    )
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
            Y: 214. - (values[i] as f32 / max) * 41.,
        };
        let area = factory.CreatePathGeometry()?;
        let path = area.Open()?;
        path.BeginFigure(Vector2 { X: 31., Y: 214. }, D2D1_FIGURE_BEGIN_FILLED);
        for i in 0..values.len() {
            path.AddLine(point(i));
        }
        path.AddLine(Vector2 { X: 266., Y: 214. });
        path.EndFigure(D2D1_FIGURE_END_CLOSED);
        path.Close()?;
        let stops = [
            D2D1_GRADIENT_STOP { position: 0., color: ink(MINT, 80) },
            D2D1_GRADIENT_STOP { position: 1., color: ink(MINT, 4) },
        ];
        let gradient = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let brush = rt.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2 { X: 31., Y: 173. },
                endPoint: Vector2 { X: 31., Y: 214. },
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
            let marker = rt.CreateSolidColorBrush(&ink(WHITE, 180), None)?;
            rt.DrawLine(Vector2 { X: tip.X, Y: 170. }, Vector2 { X: tip.X, Y: 216. }, &marker, 1., None);
            rt.FillEllipse(&D2D1_ELLIPSE { point: tip, radiusX: 5., radiusY: 5. }, &marker);
        }
        rt.FillEllipse(&D2D1_ELLIPSE { point: tip, radiusX: 3., radiusY: 3. }, &stroke);
        Ok(())
    }
}
