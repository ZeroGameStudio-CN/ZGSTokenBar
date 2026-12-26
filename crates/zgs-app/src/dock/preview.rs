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
    Chart(Vec<i32>),
}

#[derive(Hash)]
pub(crate) struct PreviewCard(Vec<Item>);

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
    fn shell(title: &str, subtitle: &str, status: &str, color: u32, footer: &str, action: &str) -> Self {
        let mut c = Self(Vec::with_capacity(100));
        c.tile(21, 20, 4, 17, 2, color, 255);
        c.text(Title, WHITE, 35, 28, 176, title);
        c.text(Small, DIM, 216, 29, 275, subtitle);
        c.tile(498, 15, 120, 26, 13, color, 24);
        c.tile(510, 25, 6, 6, 3, color, 255);
        c.text(Right, color, 521, 28, 83, status);
        c.line(20, 54, 600);
        c.line(20, 392, 600);
        c.text(Small, DIM, 22, 410, 374, footer);
        c.text(Detail, BLUE, 402, 410, 215, action);
        c
    }
    fn split(&mut self) {
        self.tile(300, 74, 1, 298, 0, WHITE, 24);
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
                    Item::Chart(points) => {
                        let _ = draw_curve(&renderer.d2d, rt, points);
                    }
                }
            }
        }
    }

    pub(crate) fn rate(
        rate: &LiveOutputRate,
        tokens: &UnifiedTokenSummary,
        turns: &[ConversationTurn],
        offset: usize,
        sys: &SystemMetricsSnapshot,
        zh: bool,
    ) -> Self {
        let active = rate.total_tok_s.is_some_and(|v| v >= 0.05);
        let start = offset.min(turns.len().saturating_sub(4));
        let subtitle = match (turns.len() > 4, zh) {
            (true, true) => {
                format!("30 秒均速    ·    会话 {}–{} / {}    滚轮浏览", start + 1, start + 4, turns.len())
            }
            (true, false) => {
                format!("30s avg   ·   Chats {}–{} / {}   Scroll", start + 1, start + 4, turns.len())
            }
            (false, true) => "30 秒滑动均速".into(),
            (false, false) => "30s moving average".into(),
        };
        let mut c = Self::shell(
            if zh { "实时吞吐" } else { "Throughput" },
            &subtitle,
            &if zh {
                format!("活跃 {} 个", rate.active_session_count)
            } else {
                format!("{} active", rate.active_session_count)
            },
            if active { MINT } else { DIM },
            &network_summary(sys, zh),
            if zh { "点击查看完整用量  →" } else { "Open usage details  →" },
        );
        c.split();
        let hero = format_rate_hero_text(rate.total_tok_s);
        let (number, unit) = hero.split_once(' ').unwrap_or((&hero, ""));
        c.text(Hero, WHITE, 21, 91, 177, number);
        let unit_x = (number.len() as i32 * 19 + 27).min(206);
        c.text(Body, DIM, unit_x, 98, 65, unit);
        c.text(
            Small,
            MINT,
            22,
            124,
            124,
            format!("{} {:.1}", if zh { "已确认" } else { "Recorded" }, round_1dp(rate.measured_tok_s)),
        );
        c.text(
            Detail,
            BLUE,
            146,
            124,
            131,
            format!("{} ≈{:.1}", if zh { "在途" } else { "Live" }, round_1dp(rate.estimated_tok_s)),
        );
        c.tile(21, 142, 257, 81, 9, BLUE, 13);
        c.text(Small, DIM, 31, 157, 166, format_rate_peak_label(rate_sparkline_peak(rate), zh));
        let last = rate.latest_response_at.map(|at| (rate.captured_at - at).num_seconds().max(0));
        c.text(
            Detail,
            DIM,
            198,
            157,
            69,
            last.map(|s| if zh { format!("{s}s 前") } else { format!("{s}s ago") })
                .unwrap_or_else(|| "—".into()),
        );
        c.0.push(Item::Chart(
            rate.sparkline_60s.iter().map(|v| (round_1dp(*v) * 10.0).round() as i32).collect(),
        ));
        c.text(Body, TEXT, 22, 245, 142, if zh { "平台贡献" } else { "Providers" });
        c.text(Detail, DIM, 128, 245, 149, "tok/s  ·  LLM");
        let mut visible = rate
            .providers
            .iter()
            .filter(|p| p.window_tok_s > 0. || p.generating + p.tools > 0)
            .take(4)
            .peekable();
        if visible.peek().is_none() {
            c.text(Small, DIM, 22, 284, 254, if zh { "近 30 秒暂无输出" } else { "No output in the last 30s" });
        }
        for (i, p) in visible.enumerate() {
            let y = 272 + i as i32 * 30;
            let col = accent(&p.provider_id);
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
        let generating = rate.generating_count;
        let tools = rate.tools_count;
        c.text(Body, WHITE, 320, 80, 115, if zh { "活跃与近期会话" } else { "Recent chats" });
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
        if turns.is_empty() {
            c.text(
                Small,
                DIM,
                320,
                157,
                292,
                if zh { "暂无会话，等待模型输出" } else { "Waiting for the first response" },
            );
        }
        for (i, t) in turns.iter().skip(start).take(4).enumerate() {
            let y = 110 + i as i32 * 43;
            let col = accent(&t.provider_id);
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
        c.text(Body, WHITE, 320, 294, 130, if zh { "用量活动" } else { "Token activity" });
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
        let days: Vec<_> = tokens.heatmap_84d.iter().rev().take(84).collect();
        let max = days.iter().map(|d| d.total).max().unwrap_or(1).max(1);
        for i in 0..84 {
            let value = days.get(i).map_or(0, |d| d.total.max(0));
            let alpha = if value > 0 { 45 + (210.0 * (value as f64 / max as f64).sqrt()) as u8 } else { 20 };
            let j = 83 - i as i32;
            c.tile(321 + j / 7 * 9, 316 + j % 7 * 8, 7, 6, 1, MINT, alpha);
        }
        let labels = if zh { ["今日", "日均", "累计"] } else { ["Today", "Daily avg", "All time"] };
        for (i, (label, n)) in labels
            .into_iter()
            .zip([tokens.today_total, tokens.day_average_84d, tokens.all_time_total])
            .enumerate()
        {
            let y = 320 + i as i32 * 23;
            c.text(Small, DIM, 448, y, 76, label);
            c.text(Right, if i == 0 { MINT } else { WHITE }, 525, y, 91, fmt_tokens_short(n));
        }
        c
    }

    pub(crate) fn system(s: &SystemMetricsSnapshot, zh: bool) -> Self {
        let mut c = Self::shell(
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
            if zh { "点击查看资源详情  →" } else { "Open resource details  →" },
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
        for (i, p) in s.top_processes.iter().take(5).enumerate() {
            let y = 116 + i as i32 * 36;
            if i % 2 == 0 {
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
            c.tile(x, 329, 142, 45, 8, tint, 16);
            c.text(Small, tint, x + 9, 351, 66, label);
            c.text(Right, WHITE, x + 72, 351, 61, fmt_bytes_short(n as f64));
        }
        c
    }

    pub(crate) fn quota(r: &DockRingItem, zh: bool) -> Self {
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
                "移动鼠标切换账户".into()
            } else {
                "Hover another ring to switch accounts".into()
            },
            if zh { "点击查看全部额度与策略  →" } else { "Open all quotas  →" },
        );
        c.split();
        c.icon(&r.provider, 23, 80, 34);
        c.text(Title, WHITE, 69, 86, 204, &r.label);
        c.text(Small, DIM, 69, 107, 205, r.badge.as_deref().unwrap_or(&r.provider));
        c.text(Small, TEXT, 23, 142, 253, r.account_hint.as_deref().unwrap_or("—"));
        c.tile(21, 169, 257, 132, 11, color, 14);
        c.text(
            Small,
            DIM,
            36,
            191,
            222,
            if r.balance_text.is_some() && r.remaining_percent.is_none() {
                if zh { "可用余额" } else { "Balance" }
            } else if zh {
                "主要窗口剩余"
            } else {
                "Primary remaining"
            },
        );
        let remaining = r
            .remaining_percent
            .map(|v| format!("{v:.0}%"))
            .or_else(|| r.balance_text.clone())
            .unwrap_or_else(|| "—".into());
        c.text(Hero, color, 35, 229, 225, remaining);
        c.bar(36, 259, 226, 6, r.remaining_percent, color);
        if let Some(expected) = r.expected_remaining_percent {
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
        if let Some(w) =
            r.windows.iter().filter(|w| w.resets_at.is_some_and(|t| t > now)).min_by_key(|w| w.resets_at)
        {
            c.text(Small, DIM, 23, 332, 250, if zh { "下次重置" } else { "Next reset" });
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
        let rows = r.windows.len().clamp(3, 5) as i32;
        for (i, w) in r.windows.iter().take(5).enumerate() {
            let y = 113 + i as i32 * (280 / rows);
            let rem = w.remaining_percent();
            let tint = match rem {
                Some(x) if x <= 15. => ROSE,
                Some(x) if x <= 30. => GOLD,
                _ => accent(&r.provider),
            };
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

    pub(crate) fn router(r: &RouterOverview, scope: &str, zh: bool) -> Self {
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
            if zh { "点击打开 Router 看板  →" } else { "Open Router dashboard  →" },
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
        let mut summary = RouterDurationSummary::from_days(&r.history_days, scope, &date);
        let mut today = scope.eq_ignore_ascii_case("today");
        if today && summary.total == 0 {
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
        rt.FillEllipse(&D2D1_ELLIPSE { point: point(values.len() - 1), radiusX: 3., radiusY: 3. }, &stroke);
        Ok(())
    }
}
