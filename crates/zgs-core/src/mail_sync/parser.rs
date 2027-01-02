use std::collections::HashMap;

use base64::Engine;
use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Utc};

use crate::paths::hash_usage_identity;
use crate::providers::accounts::SubscriptionTargetInfo;
use crate::settings::{
    SUBSCRIPTION_CYCLE_MONTHLY, SUBSCRIPTION_CYCLE_NONE, SUBSCRIPTION_CYCLE_YEARLY,
    add_months_clamped,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedSubscriptionEvent {
    pub canonical_key: String,
    pub aliases: Vec<String>,
    pub account_id: Option<String>,
    pub label: Option<String>,
    pub plan: Option<String>,
    pub active_until: NaiveDate,
    pub renew_cycle: String,
    pub event_kind: String, // "renewed" | "subscribed" | "canceled"
    pub email_date: DateTime<Utc>,
    pub uid: u32,
}

#[derive(Debug, Default)]
struct ParsedHeaders {
    by_name: HashMap<String, Vec<String>>,
}

impl ParsedHeaders {
    fn parse(raw: &[u8]) -> Self {
        let text = String::from_utf8_lossy(raw);
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        let mut cur_name: Option<String> = None;
        let mut cur_val = String::new();
        for raw_line in text.lines() {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                break;
            }
            if line.starts_with(' ') || line.starts_with('\t') {
                if cur_name.is_some() {
                    if !cur_val.is_empty() {
                        cur_val.push(' ');
                    }
                    cur_val.push_str(line.trim());
                }
                continue;
            }
            if let Some(name) = cur_name.take() {
                by_name
                    .entry(name)
                    .or_default()
                    .push(decode_rfc2047_words(&cur_val));
                cur_val.clear();
            }
            if let Some((k, v)) = line.split_once(':') {
                cur_name = Some(k.trim().to_ascii_lowercase());
                cur_val.push_str(v.trim());
            }
        }
        if let Some(name) = cur_name {
            by_name
                .entry(name)
                .or_default()
                .push(decode_rfc2047_words(&cur_val));
        }
        Self { by_name }
    }

    fn first(&self, name: &str) -> Option<&str> {
        self.by_name
            .get(&name.to_ascii_lowercase())
            .and_then(|v| v.first())
            .map(String::as_str)
    }

    fn all(&self, name: &str) -> &[String] {
        self.by_name
            .get(&name.to_ascii_lowercase())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

pub(crate) fn parse_google_billing_email(
    raw_headers: &[u8],
    raw_body: &[u8],
    internal_date: Option<&str>,
    uid: u32,
    mailbox_email: Option<&str>,
    known_accounts: &[SubscriptionTargetInfo],
) -> Option<ParsedSubscriptionEvent> {
    let headers = ParsedHeaders::parse(raw_headers);
    let subject = headers.first("subject").unwrap_or("").trim();
    let from = headers.first("from").unwrap_or("").trim();
    let ct = headers.first("content-type").unwrap_or("");
    let cte = headers.first("content-transfer-encoding").unwrap_or("");
    let body_text = decode_mime_body(raw_body, ct, cte);
    let combined = format!("{subject}\n{body_text}");
    let combined_lower = combined.to_ascii_lowercase();

    // 1) Require verified RFC-5322 `From:` mailbox domain at `google.com` (or subdomain).
    // Never trust display names, suffix domains like `google.com.evil.tld`, or body-quoted strings.
    if !is_trusted_google_sender(from) {
        return None;
    }

    // 2) Must refer specifically to a Google AI Ultra / Google AI Pro / Google One AI subscription.
    if !is_google_ai_subscription_email(&combined, &combined_lower) {
        return None;
    }

    // 3) Reject non-billing notifications (security alerts, generic marketing, sign-in notices).
    let is_cancel = is_cancellation_email(&combined, &combined_lower);
    let is_billing = is_cancel || is_billing_receipt_email(&combined, &combined_lower);
    if !is_billing {
        return None;
    }

    // 4) Parse email timestamp (Date header -> IMAP INTERNALDATE -> fallback none).
    let email_date = headers
        .first("date")
        .and_then(parse_email_timestamp)
        .or_else(|| internal_date.and_then(parse_email_timestamp))?;

    // 5) Determine cycle & target expiry/renewal date.
    let is_yearly = contains_any(
        &combined_lower,
        &[
            "annual", "yearly", "/year", "per year", "every year", "12 months", "按年", "每年",
            "年付", "年额", "年間", "年額",
        ],
    );
    let renew_cycle = if is_cancel {
        SUBSCRIPTION_CYCLE_NONE.to_string()
    } else if is_yearly {
        SUBSCRIPTION_CYCLE_YEARLY.to_string()
    } else {
        SUBSCRIPTION_CYCLE_MONTHLY.to_string()
    };

    let email_local_date = email_date.with_timezone(&Local).date_naive();
    let active_until = if is_cancel {
        extract_date_near_keywords(
            &combined,
            &[
                "access until",
                "benefits until",
                "continue until",
                "ends on",
                "end on",
                "expires on",
                "expire on",
                "valid until",
                "through",
                "until",
                "有效期至",
                "到期",
                "使用期限",
                "之前",
                "截至",
                "まで",
                "終了日",
                "有効期限",
            ],
            email_local_date,
        )
        .or_else(|| extract_future_or_recent_date(&combined, email_local_date))?
    } else {
        extract_date_near_keywords(
            &combined,
            &[
                "next billing date",
                "next charge date",
                "next payment date",
                "auto-renews on",
                "auto renews on",
                "renews on",
                "renewal date",
                "will renew on",
                "automatically renew on",
                "下次续费",
                "下次扣款",
                "下次付款",
                "自动续订",
                "续费日期",
                "续订日期",
                "次回請求",
                "次回更新",
                "自動更新",
            ],
            email_local_date,
        )
        .or_else(|| {
            let order_date = extract_date_near_keywords(
                &combined,
                &[
                    "order date",
                    "purchase date",
                    "transaction date",
                    "date:",
                    "订单日期",
                    "购买日期",
                    "交易日期",
                    "日期：",
                    "日期:",
                    "ご注文日",
                    "購入日",
                ],
                email_local_date,
            )
            .unwrap_or(email_local_date);
            let step = if is_yearly { 12 } else { 1 };
            add_months_clamped(order_date, step)
        })?
    };

    // 6) Attribute unambiguously to a known Antigravity account by SHA-256(email).
    let target = attribute_target_account(&headers, &body_text, mailbox_email, known_accounts)?;

    let event_kind = if is_cancel {
        "canceled"
    } else if contains_any(
        &combined_lower,
        &["welcome", "欢迎", "开始订阅", "subscribed", "ご利用を開始"],
    ) {
        "subscribed"
    } else {
        "renewed"
    };

    Some(ParsedSubscriptionEvent {
        canonical_key: target.canonical_key.clone(),
        aliases: target.aliases.clone(),
        account_id: target.account_id.clone(),
        label: target.label.clone(),
        plan: target.plan.clone(),
        active_until,
        renew_cycle,
        event_kind: event_kind.to_string(),
        email_date,
        uid,
    })
}

fn strip_rfc5322_quoted_and_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut in_quote = false;
    let mut comment_depth = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if in_quote {
            if ch == '\\' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if ch == '"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if comment_depth > 0 {
            if ch == '\\' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if ch == '(' {
                comment_depth += 1;
            } else if ch == ')' {
                comment_depth -= 1;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_quote = true;
            out.push(' ');
            i += 1;
            continue;
        }
        if ch == '(' {
            comment_depth = 1;
            out.push(' ');
            i += 1;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn valid_addr_spec(raw: &str) -> Option<String> {
    let t = raw.trim();
    let (local, domain) = t.split_once('@')?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return None;
    }
    if local
        .bytes()
        .any(|b| !b.is_ascii_graphic() || matches!(b, b'<' | b'>' | b',' | b'"' | b'(' | b')'))
    {
        return None;
    }
    if !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.starts_with('-')
        || domain.ends_with('-')
        || domain.contains("..")
        || !domain.bytes().all(is_email_domain_byte)
    {
        return None;
    }
    Some(format!(
        "{}@{}",
        local.to_ascii_lowercase(),
        domain.to_ascii_lowercase()
    ))
}

pub(crate) fn extract_from_addr_specs(from_header: &str) -> Vec<String> {
    let cleaned = strip_rfc5322_quoted_and_comments(from_header);
    let mut out = Vec::new();
    for part in cleaned.split(',') {
        let piece = part.trim();
        if piece.is_empty() {
            continue;
        }
        let candidate = if piece.contains('<') || piece.contains('>') {
            let Some(lt) = piece.find('<') else {
                return Vec::new();
            };
            let rest = &piece[lt + 1..];
            let Some(gt) = rest.find('>') else {
                return Vec::new();
            };
            if rest[gt + 1..].contains('<') || rest[gt + 1..].contains('>') {
                return Vec::new();
            }
            // Strip optional RFC-5322 obsolete source-route `@route1,@route2:addr@domain`.
            let inside = rest[..gt].trim();
            inside.rsplit_once(':').map_or(inside, |(_, addr)| addr.trim())
        } else {
            piece
        };
        match valid_addr_spec(candidate) {
            Some(addr) => out.push(addr),
            None => return Vec::new(),
        }
    }
    out
}

pub(crate) fn is_trusted_google_sender(from_header: &str) -> bool {
    let addrs = extract_from_addr_specs(from_header);
    !addrs.is_empty()
        && addrs.iter().all(|addr| {
            addr.rsplit_once('@')
                .is_some_and(|(_, domain)| domain == "google.com" || domain.ends_with(".google.com"))
        })
}

fn is_google_ai_subscription_email(text: &str, lower: &str) -> bool {
    if contains_any(
        lower,
        &[
            "google ai ultra",
            "google ai pro",
            "ai ultra",
            "ai pro",
            "google one ai",
            "ai premium",
            "gemini advanced",
        ],
    ) {
        return true;
    }
    if contains_any(text, &["AI 进阶", "AI 尊享", "AI 专业", "Google AI"]) {
        return true;
    }
    lower.contains("google one")
        && contains_any(lower, &["ultra", "gemini", "ai ", "2 tb", "30 tb"])
}

fn is_cancellation_email(text: &str, lower: &str) -> bool {
    contains_any(
        lower,
        &[
            "has been canceled",
            "has been cancelled",
            "is canceled",
            "is cancelled",
            "subscription canceled",
            "subscription cancelled",
            "canceled your subscription",
            "cancelled your subscription",
            "won't automatically renew",
            "will not automatically renew",
            "will not renew",
            "won't renew",
            "turned off auto-renew",
            "auto-renew is off",
        ],
    ) || contains_any(
        text,
        &[
            "已取消",
            "取消订阅",
            "不会自动续订",
            "停止自动续订",
            "不再自动续费",
            "解約されました",
            "キャンセルされました",
            "自動更新されません",
        ],
    )
}

fn is_billing_receipt_email(text: &str, lower: &str) -> bool {
    contains_any(
        lower,
        &[
            "order receipt",
            "order number",
            "gpa.",
            "next billing",
            "next charge",
            "renews on",
            "auto-renews",
            "renewal date",
            "payment receipt",
            "subscription",
            "your google one membership",
            "welcome to google ai",
            "thank you for your purchase",
        ],
    ) || contains_any(
        text,
        &[
            "订单收据",
            "订单号",
            "下次续费",
            "下次扣款",
            "自动续订",
            "订阅成功",
            "付款成功",
            "会员资格",
            "ご注文明細",
            "領収書",
            "次回請求",
            "次回更新",
            "定期購入",
        ],
    )
}

fn attribute_target_account<'a>(
    headers: &ParsedHeaders,
    body: &str,
    mailbox_email: Option<&str>,
    known: &'a [SubscriptionTargetInfo],
) -> Option<&'a SubscriptionTargetInfo> {
    let agy_accounts: Vec<&SubscriptionTargetInfo> = known
        .iter()
        .filter(|acc| acc.provider.as_deref() == Some("antigravity"))
        .collect();
    if agy_accounts.is_empty() {
        return None;
    }

    let match_email = |addr: &str| -> Option<&'a SubscriptionTargetInfo> {
        let lower = addr.trim().to_ascii_lowercase();
        if lower.is_empty()
            || lower.ends_with("@google.com")
            || lower.contains("noreply")
            || lower.contains("no-reply")
        {
            return None;
        }
        let id_hash = hash_usage_identity(Some(&lower))?;
        let expected_key = format!("antigravity:id:{id_hash}");
        agy_accounts
            .iter()
            .copied()
            .find(|acc| acc.canonical_key.eq_ignore_ascii_case(&expected_key))
    };

    let mailbox_lower = mailbox_email.map(|s| s.trim().to_ascii_lowercase());

    // Priority 1: Explicit forwarding / original recipient headers & forwarded body lines,
    // preferring a known AGY account distinct from the primary mailbox owner when forwarded.
    let mut tier1 = Vec::new();
    for hdr in [
        "x-forwarded-to",
        "x-forwarded-for",
        "x-original-to",
        "envelope-to",
        "resent-to",
    ] {
        for v in headers.all(hdr) {
            tier1.extend(extract_emails(v));
        }
    }
    for line in body.lines().take(240) {
        let low = line.to_ascii_lowercase();
        if low.starts_with("to:")
            || low.starts_with("delivered-to:")
            || low.starts_with("account:")
            || low.starts_with("google account:")
            || line.starts_with("收件人:")
            || line.starts_with("收件人：")
            || line.starts_with("账号:")
            || line.starts_with("账号：")
            || line.starts_with("宛先:")
            || line.starts_with("宛先：")
            || low.contains("forwarded message")
            || low.contains("account ")
        {
            tier1.extend(extract_emails(line));
        }
    }
    // Check non-mailbox-owner matches first (forwarded from sub-account into primary inbox).
    for addr in &tier1 {
        if mailbox_lower.as_deref() != Some(addr.as_str())
            && let Some(acc) = match_email(addr)
        {
            return Some(acc);
        }
    }

    // Priority 2: Delivered-To / To headers (again preferring non-owner first, then owner).
    let mut tier2 = Vec::new();
    for hdr in ["delivered-to", "to"] {
        for v in headers.all(hdr) {
            tier2.extend(extract_emails(v));
        }
    }
    for addr in &tier2 {
        if mailbox_lower.as_deref() != Some(addr.as_str())
            && let Some(acc) = match_email(addr)
        {
            return Some(acc);
        }
    }

    // Priority 3: Any other known AGY email mentioned in the body (e.g. "Account: user@gmail.com").
    for addr in extract_emails(body) {
        if mailbox_lower.as_deref() != Some(addr.as_str())
            && let Some(acc) = match_email(&addr)
        {
            return Some(acc);
        }
    }

    // Priority 4: Mailbox owner itself (direct receipt in that account's own mailbox).
    for addr in tier1.iter().chain(tier2.iter()) {
        if let Some(acc) = match_email(addr) {
            return Some(acc);
        }
    }
    if let Some(owner) = mailbox_lower.as_deref()
        && let Some(acc) = match_email(owner)
    {
        return Some(acc);
    }

    None
}

pub(crate) fn extract_emails(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let mut start = i;
            while start > 0 && is_email_local_byte(bytes[start - 1]) {
                start -= 1;
            }
            let mut end = i + 1;
            while end < bytes.len() && is_email_domain_byte(bytes[end]) {
                end += 1;
            }
            if start < i && end > i + 2 {
                let candidate = text[start..end]
                    .trim_matches(|c: char| matches!(c, '.' | '-' | '_'))
                    .to_ascii_lowercase();
                if let Some((local, domain)) = candidate.split_once('@')
                    && !local.is_empty()
                    && domain.contains('.')
                    && !domain.starts_with('.')
                    && !domain.ends_with('.')
                    && !out.iter().any(|x| x == &candidate)
                {
                    out.push(candidate);
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

fn is_email_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

fn extract_date_near_keywords(
    text: &str,
    keywords: &[&str],
    ref_date: NaiveDate,
) -> Option<NaiveDate> {
    let lines: Vec<&str> = text.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        let matched = keywords
            .iter()
            .any(|kw| lower.contains(&kw.to_ascii_lowercase()) || line.contains(kw));
        if !matched {
            continue;
        }
        // Check same line first (preferring dates on/after the keyword), then immediate next line.
        let same_dates = extract_all_dates(line);
        if let Some(d) = pick_best_date(&same_dates, ref_date) {
            return Some(d);
        }
        if let Some(next_line) = lines.get(idx + 1) {
            let next_dates = extract_all_dates(next_line);
            if let Some(d) = pick_best_date(&next_dates, ref_date) {
                return Some(d);
            }
        }
    }
    None
}

fn extract_future_or_recent_date(text: &str, ref_date: NaiveDate) -> Option<NaiveDate> {
    let all = extract_all_dates(text);
    pick_best_date(&all, ref_date)
}

fn pick_best_date(dates: &[NaiveDate], ref_date: NaiveDate) -> Option<NaiveDate> {
    let sane: Vec<NaiveDate> = dates
        .iter()
        .copied()
        .filter(|d| {
            let diff = (*d - ref_date).num_days();
            (2020..=2100).contains(&d.year()) && (-30..=400).contains(&diff)
        })
        .collect();
    // Prefer a date >= ref_date (upcoming expiry/renewal), else the latest recent date.
    sane.iter()
        .copied()
        .filter(|d| *d >= ref_date)
        .min()
        .or_else(|| sane.into_iter().max())
}

pub(crate) fn extract_all_dates(text: &str) -> Vec<NaiveDate> {
    let mut out = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        // 1) YYYY-MM-DD / YYYY/MM/DD / YYYY.MM.DD / YYYY年M月D日
        if i + 6 <= n
            && chars[i].is_ascii_digit()
            && let Some((d, adv)) = parse_ymd_at(&chars, i)
        {
            out.push(d);
            i += adv;
            continue;
        }
        // 2) Month D, YYYY (e.g., Jan 22, 2027 / January 22, 2027)
        if chars[i].is_ascii_alphabetic()
            && let Some((d, adv)) = parse_en_mdy_at(&chars, i)
        {
            out.push(d);
            i += adv;
            continue;
        }
        // 3) D Month YYYY (e.g., 22 Jan 2027 / 22 January 2027)
        if chars[i].is_ascii_digit()
            && let Some((d, adv)) = parse_en_dmy_at(&chars, i)
        {
            out.push(d);
            i += adv;
            continue;
        }
        i += 1;
    }
    out
}

fn parse_ymd_at(chars: &[char], start: usize) -> Option<(NaiveDate, usize)> {
    if start > 0 && chars[start - 1].is_ascii_digit() {
        return None;
    }
    if start + 4 >= chars.len()
        || !chars[start..start + 4].iter().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let y: i32 = chars[start..start + 4].iter().collect::<String>().parse().ok()?;
    if !(2000..=2100).contains(&y) {
        return None;
    }
    let sep1 = chars[start + 4];
    if !matches!(sep1, '-' | '/' | '.' | '年') {
        return None;
    }
    let mut pos = start + 5;
    while pos < chars.len() && chars[pos] == ' ' {
        pos += 1;
    }
    let (m, pos2) = take_u32_1_or_2(chars, pos)?;
    let sep2 = *chars.get(pos2)?;
    let valid_sep2 = if sep1 == '年' { sep2 == '月' } else { sep2 == sep1 };
    if !valid_sep2 {
        return None;
    }
    let mut pos3 = pos2 + 1;
    while pos3 < chars.len() && chars[pos3] == ' ' {
        pos3 += 1;
    }
    let (d, mut end) = take_u32_1_or_2(chars, pos3)?;
    if end < chars.len() && chars[end].is_ascii_digit() {
        return None;
    }
    if sep1 == '年' && chars.get(end) == Some(&'日') {
        end += 1;
    }
    let date = NaiveDate::from_ymd_opt(y, m, d)?;
    Some((date, end - start))
}

fn parse_en_mdy_at(chars: &[char], start: usize) -> Option<(NaiveDate, usize)> {
    if start > 0 && chars[start - 1].is_ascii_alphabetic() {
        return None;
    }
    let mut pos = start;
    while pos < chars.len() && chars[pos].is_ascii_alphabetic() {
        pos += 1;
    }
    let word: String = chars[start..pos].iter().collect();
    let m = parse_english_month(&word)?;
    if chars.get(pos) == Some(&'.') {
        pos += 1;
    }
    if chars.get(pos) != Some(&' ') {
        return None;
    }
    while pos < chars.len() && chars[pos] == ' ' {
        pos += 1;
    }
    let (d, mut pos2) = take_u32_1_or_2(chars, pos)?;
    if chars.get(pos2) == Some(&',') {
        pos2 += 1;
    }
    if chars.get(pos2) != Some(&' ') {
        return None;
    }
    while pos2 < chars.len() && chars[pos2] == ' ' {
        pos2 += 1;
    }
    if pos2 + 4 > chars.len() || !chars[pos2..pos2 + 4].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if pos2 + 4 < chars.len() && chars[pos2 + 4].is_ascii_digit() {
        return None;
    }
    let y: i32 = chars[pos2..pos2 + 4].iter().collect::<String>().parse().ok()?;
    let date = NaiveDate::from_ymd_opt(y, m, d)?;
    Some((date, pos2 + 4 - start))
}

fn parse_en_dmy_at(chars: &[char], start: usize) -> Option<(NaiveDate, usize)> {
    if start > 0 && chars[start - 1].is_ascii_digit() {
        return None;
    }
    let (d, mut pos) = take_u32_1_or_2(chars, start)?;
    if chars.get(pos) != Some(&' ') {
        return None;
    }
    while pos < chars.len() && chars[pos] == ' ' {
        pos += 1;
    }
    let m_start = pos;
    while pos < chars.len() && chars[pos].is_ascii_alphabetic() {
        pos += 1;
    }
    if pos == m_start {
        return None;
    }
    let word: String = chars[m_start..pos].iter().collect();
    let m = parse_english_month(&word)?;
    if chars.get(pos) == Some(&'.') || chars.get(pos) == Some(&',') {
        pos += 1;
    }
    if chars.get(pos) != Some(&' ') {
        return None;
    }
    while pos < chars.len() && chars[pos] == ' ' {
        pos += 1;
    }
    if pos + 4 > chars.len() || !chars[pos..pos + 4].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if pos + 4 < chars.len() && chars[pos + 4].is_ascii_digit() {
        return None;
    }
    let y: i32 = chars[pos..pos + 4].iter().collect::<String>().parse().ok()?;
    let date = NaiveDate::from_ymd_opt(y, m, d)?;
    Some((date, pos + 4 - start))
}

fn take_u32_1_or_2(chars: &[char], start: usize) -> Option<(u32, usize)> {
    if start >= chars.len() || !chars[start].is_ascii_digit() {
        return None;
    }
    let mut end = start + 1;
    if end < chars.len() && chars[end].is_ascii_digit() {
        end += 1;
    }
    let v: u32 = chars[start..end].iter().collect::<String>().parse().ok()?;
    Some((v, end))
}

fn parse_english_month(word: &str) -> Option<u32> {
    match word.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

pub(crate) fn parse_email_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    // Strip trailing parenthetical TZ comment like "(UTC)" or "(PST)" and retry RFC 2822.
    if let Some(paren) = trimmed.rfind('(') {
        let stripped = trimmed[..paren].trim();
        if let Ok(dt) = DateTime::parse_from_rfc2822(stripped) {
            return Some(dt.with_timezone(&Utc));
        }
    }
    // IMAP INTERNALDATE format: "30-Dec-2026 14:20:00 +0800"
    if let Ok(dt) = DateTime::parse_from_str(trimmed, "%d-%b-%Y %H:%M:%S %z") {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_str(trimmed, "%e-%b-%Y %H:%M:%S %z") {
        return Some(dt.with_timezone(&Utc));
    }
    // Last fallback: YYYY-MM-DD
    if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        let ndt = d.and_hms_opt(12, 0, 0)?;
        return Local
            .from_local_datetime(&ndt)
            .earliest()
            .map(|dt| dt.with_timezone(&Utc));
    }
    None
}

pub(crate) fn decode_rfc2047_words(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("=?") {
        let before = &rest[..start];
        // RFC 2047 ignores whitespace strictly between adjacent encoded words.
        if !(before.chars().all(char::is_whitespace) && !out.is_empty()) {
            out.push_str(before);
        }
        let after_start = &rest[start + 2..];
        let Some(q1) = after_start.find('?') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let after_q1 = &after_start[q1 + 1..];
        let Some(q2) = after_q1.find('?') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let raw_charset = &after_start[..q1];
        let charset = raw_charset.split('*').next().unwrap_or(raw_charset).trim();
        let encoding = &after_q1[..q2];
        let payload_rest = &after_q1[q2 + 1..];
        let Some(end) = payload_rest.find("?=") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let payload = &payload_rest[..end];
        let decoded = if encoding.eq_ignore_ascii_case("B") {
            let compact: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
            base64::engine::general_purpose::STANDARD
                .decode(compact.as_bytes())
                .ok()
                .map(|b| decode_bytes_with_charset(&b, Some(charset)))
        } else if encoding.eq_ignore_ascii_case("Q") {
            Some(decode_bytes_with_charset(
                &decode_quoted_printable(payload.as_bytes(), true),
                Some(charset),
            ))
        } else {
            None
        };
        if let Some(text) = decoded {
            out.push_str(&text);
        } else {
            out.push_str(&rest[start..start + 2 + q1 + 1 + q2 + 1 + end + 2]);
        }
        rest = &payload_rest[end + 2..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn decode_bytes_with_charset(bytes: &[u8], charset: Option<&str>) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let norm = charset
        .map(|c| c.trim().trim_matches('"').trim_matches('\'').to_ascii_lowercase())
        .unwrap_or_default();
    if norm.is_empty() || matches!(norm.as_str(), "utf-8" | "utf8" | "us-ascii" | "ascii") {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    if matches!(norm.as_str(), "iso-8859-1" | "latin1" | "latin-1" | "iso_8859-1") {
        return bytes.iter().map(|&b| b as char).collect();
    }
    if matches!(norm.as_str(), "utf-16" | "utf-16le" | "utf-16be") {
        let (be, slice) = if bytes.starts_with(&[0xFE, 0xFF]) {
            (true, &bytes[2..])
        } else if bytes.starts_with(&[0xFF, 0xFE]) {
            (false, &bytes[2..])
        } else {
            (norm == "utf-16be", bytes)
        };
        let units: Vec<u16> = slice
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| if be { u16::from_be_bytes(c) } else { u16::from_le_bytes(c) })
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let code_page = match norm.as_str() {
        "gbk" | "gb2312" | "gb_2312-80" | "cp936" | "ms936" | "csgb2312" => Some(936u32),
        "gb18030" => Some(54936u32),
        "big5" | "cp950" | "csbig5" => Some(950u32),
        "shift_jis" | "shift-jis" | "sjis" | "cp932" | "windows-31j" | "x-sjis" => Some(932u32),
        "euc-jp" | "x-euc-jp" => Some(51932u32),
        "iso-2022-jp" | "csiso2022jp" => Some(50220u32),
        "euc-kr" | "ks_c_5601-1987" | "cp949" | "korean" => Some(949u32),
        "windows-1252" | "cp1252" | "x-cp1252" => Some(1252u32),
        "iso-8859-15" | "latin9" => Some(28605u32),
        _ => None,
    };
    if let Some(cp) = code_page
        && let Some(decoded) = decode_windows_codepage(bytes, cp)
    {
        return decoded;
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn decode_windows_codepage(bytes: &[u8], code_page: u32) -> Option<String> {
    unsafe extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            dw_flags: u32,
            lp_multi_byte_str: *const u8,
            cb_multi_byte: i32,
            lp_wide_char_str: *mut u16,
            cch_wide_char: i32,
        ) -> i32;
    }
    let len = i32::try_from(bytes.len()).ok()?;
    let needed = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
        )
    };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            needed,
        )
    };
    if written <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&wide[..written as usize]))
}

fn extract_mime_charset(content_type: &str) -> Option<String> {
    let lower = content_type.to_ascii_lowercase();
    let idx = lower.find("charset=")?;
    let rest = content_type[idx + 8..].trim_start();
    let val = if let Some(inner) = rest.strip_prefix('"') {
        inner.split('"').next().unwrap_or("")
    } else if let Some(inner) = rest.strip_prefix('\'') {
        inner.split('\'').next().unwrap_or("")
    } else {
        rest.split(|c: char| c == ';' || c.is_whitespace())
            .next()
            .unwrap_or("")
    };
    let clean = val.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

pub(crate) fn decode_mime_body(raw: &[u8], content_type: &str, transfer_encoding: &str) -> String {
    let ct_lower = content_type.to_ascii_lowercase();
    if ct_lower.contains("multipart/")
        && let Some(boundary) = extract_mime_boundary(content_type)
    {
        return decode_multipart(raw, &boundary, 0);
    }
    let charset = extract_mime_charset(content_type);
    let decoded_bytes = decode_transfer(raw, transfer_encoding);
    let text = decode_bytes_with_charset(&decoded_bytes, charset.as_deref());
    if ct_lower.contains("text/html") || text.trim_start().starts_with('<') {
        strip_html_to_text(&text)
    } else {
        text
    }
}

fn split_bytes_delim<'a>(haystack: &'a [u8], needle: &[u8]) -> Vec<&'a [u8]> {
    if needle.is_empty() {
        return vec![haystack];
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            parts.push(&haystack[start..i]);
            i += needle.len();
            start = i;
        } else {
            i += 1;
        }
    }
    parts.push(&haystack[start..]);
    parts
}

fn split_part_headers_and_body(part: &[u8]) -> (&[u8], &[u8]) {
    if let Some(pos) = part.windows(4).position(|w| w == b"\r\n\r\n") {
        return (&part[..pos], &part[pos + 4..]);
    }
    if let Some(pos) = part.windows(2).position(|w| w == b"\n\n") {
        return (&part[..pos], &part[pos + 2..]);
    }
    (&[], part)
}

fn decode_multipart(raw: &[u8], boundary: &str, depth: u8) -> String {
    if depth >= 4 {
        return String::new();
    }
    let delim = format!("--{boundary}");
    let mut plain_parts = Vec::new();
    let mut html_parts = Vec::new();

    for chunk in split_bytes_delim(raw, delim.as_bytes()).into_iter().skip(1) {
        if chunk.starts_with(b"--") {
            break;
        }
        let trimmed = chunk
            .strip_prefix(b"\r\n")
            .or_else(|| chunk.strip_prefix(b"\n"))
            .unwrap_or(chunk);
        let (hdr_bytes, body_bytes) = split_part_headers_and_body(trimmed);
        let hdrs = ParsedHeaders::parse(hdr_bytes);
        let ct = hdrs.first("content-type").unwrap_or("text/plain");
        let cte = hdrs.first("content-transfer-encoding").unwrap_or("");
        let charset = extract_mime_charset(ct);
        let ct_low = ct.to_ascii_lowercase();
        if ct_low.contains("multipart/")
            && let Some(sub_boundary) = extract_mime_boundary(ct)
        {
            let nested = decode_multipart(body_bytes, &sub_boundary, depth + 1);
            if !nested.trim().is_empty() {
                plain_parts.push(nested);
            }
        } else if ct_low.contains("text/plain") {
            let bytes = decode_transfer(body_bytes, cte);
            let decoded = decode_bytes_with_charset(&bytes, charset.as_deref());
            if !decoded.trim().is_empty() {
                plain_parts.push(decoded);
            }
        } else if ct_low.contains("text/html") {
            let bytes = decode_transfer(body_bytes, cte);
            let decoded = decode_bytes_with_charset(&bytes, charset.as_deref());
            let stripped = strip_html_to_text(&decoded);
            if !stripped.trim().is_empty() {
                html_parts.push(stripped);
            }
        }
    }

    // Keep `plain_parts` first so explicit plain-text lines retain priority, while preserving
    // `html_parts` fallback whenever `plain_parts` is a stub lacking billing details/dates.
    if !plain_parts.is_empty() && !html_parts.is_empty() {
        format!("{}\n{}", plain_parts.join("\n"), html_parts.join("\n"))
    } else if !plain_parts.is_empty() {
        plain_parts.join("\n")
    } else if !html_parts.is_empty() {
        html_parts.join("\n")
    } else {
        strip_html_to_text(&String::from_utf8_lossy(raw))
    }
}

fn extract_mime_boundary(content_type: &str) -> Option<String> {
    let lower = content_type.to_ascii_lowercase();
    let idx = lower.find("boundary=")?;
    let rest = content_type[idx + 9..].trim_start();
    let val = if let Some(inner) = rest.strip_prefix('"') {
        inner.split('"').next().unwrap_or("")
    } else {
        rest.split(|c: char| c == ';' || c.is_whitespace())
            .next()
            .unwrap_or("")
    };
    let clean = val.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

fn decode_transfer(raw: &[u8], encoding: &str) -> Vec<u8> {
    match encoding.trim().to_ascii_lowercase().as_str() {
        "base64" => {
            let compact: Vec<u8> = raw
                .iter()
                .copied()
                .filter(|b| !b.is_ascii_whitespace())
                .collect();
            base64::engine::general_purpose::STANDARD
                .decode(&compact)
                .unwrap_or_else(|_| raw.to_vec())
        }
        "quoted-printable" => decode_quoted_printable(raw, false),
        _ => raw.to_vec(),
    }
}

fn decode_quoted_printable(raw: &[u8], rfc2047_q: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let b = raw[i];
        if rfc2047_q && b == b'_' {
            out.push(b' ');
            i += 1;
        } else if b == b'=' {
            if !rfc2047_q && i + 1 < raw.len() && raw[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            if !rfc2047_q && i + 2 < raw.len() && raw[i + 1] == b'\r' && raw[i + 2] == b'\n' {
                i += 3;
                continue;
            }
            if i + 2 < raw.len()
                && let (Some(hi), Some(lo)) = (hex_nibble(raw[i + 1]), hex_nibble(raw[i + 2]))
            {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            out.push(b);
            i += 1;
        } else {
            out.push(b);
            i += 1;
        }
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn strip_html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len().min(32768));
    let mut in_tag = false;
    let mut in_skip = false;
    let mut tag_buf = String::new();

    for ch in html.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let tl = tag_buf.trim().to_ascii_lowercase();
                if tl.starts_with("style") || tl.starts_with("script") {
                    in_skip = true;
                } else if tl.starts_with("/style") || tl.starts_with("/script") {
                    in_skip = false;
                } else if matches!(
                    tl.split_whitespace().next().unwrap_or(""),
                    "br" | "br/" | "p" | "/p" | "div" | "/div" | "tr" | "/tr" | "li" | "/li" | "td" | "/td"
                ) {
                    out.push('\n');
                }
                tag_buf.clear();
            } else if tag_buf.len() < 48 {
                tag_buf.push(ch);
            }
        } else if ch == '<' {
            in_tag = true;
            tag_buf.clear();
        } else if !in_skip {
            out.push(ch);
        }
    }

    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&#160;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'");

    decoded
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}
