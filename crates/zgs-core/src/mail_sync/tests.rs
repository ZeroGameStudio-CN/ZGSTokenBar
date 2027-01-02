use chrono::{NaiveDate, TimeZone, Utc};

use super::imap::{
    ImapLiteral, ImapResponseItem, format_imap_since_date, parse_fetch_item,
    parse_http_proxy_endpoint, parse_proxy_endpoint, parse_search_uids,
    parse_trailing_literal_len, parse_uidvalidity, sanitize_imap_err,
};
use super::parser::{
    decode_bytes_with_charset, decode_mime_body, decode_rfc2047_words, extract_all_dates,
    is_trusted_google_sender, parse_email_timestamp, parse_google_billing_email,
};
use super::{
    MailSyncConfigureInput, apply_mail_sync_events, configure_mail_sync_account, infer_imap_host,
    normalize_proxy_setting, read_mail_sync_accounts, redact_proxy_userinfo,
    remove_mail_sync_accounts, run_mail_sync_from_fixture,
};
use crate::paths::{AppPaths, hash_usage_identity};
use crate::providers::accounts::SubscriptionTargetInfo;
use crate::providers::host_matches_no_proxy;
use crate::settings::{AppSettings, SUBSCRIPTION_SOURCE_MAIL_SYNC, SUBSCRIPTION_SOURCE_MANUAL};

fn make_agy_target(email: &str, account_id: &str, plan: &str) -> SubscriptionTargetInfo {
    let h = hash_usage_identity(Some(email)).unwrap();
    let ck = format!("antigravity:id:{h}");
    SubscriptionTargetInfo {
        canonical_key: ck.clone(),
        aliases: vec![ck, account_id.to_string()],
        account_id: Some(account_id.to_string()),
        provider: Some("antigravity".to_string()),
        label: Some(crate::paths::mask_email(email)),
        plan: Some(plan.to_string()),
    }
}

#[test]
fn proxy_endpoint_and_no_proxy_matching() {
    assert_eq!(
        parse_http_proxy_endpoint("http://127.0.0.1:7897").unwrap(),
        ("127.0.0.1".into(), 7897, None)
    );
    assert_eq!(
        parse_http_proxy_endpoint("127.0.0.1:7897").unwrap(),
        ("127.0.0.1".into(), 7897, None)
    );
    assert!(parse_http_proxy_endpoint("socks5://127.0.0.1:7897").is_err());
    assert_eq!(normalize_proxy_setting("auto").unwrap(), "auto");
    assert_eq!(normalize_proxy_setting("direct").unwrap(), "direct");
    assert_eq!(
        normalize_proxy_setting("127.0.0.1:7897").unwrap(),
        "http://127.0.0.1:7897"
    );

    assert!(host_matches_no_proxy("localhost", "localhost;127.*;*.qq.com;<local>"));
    assert!(host_matches_no_proxy("127.0.0.1", "localhost;127.*;*.qq.com;<local>"));
    assert!(host_matches_no_proxy("imap.qq.com", "localhost;127.*;*.qq.com;<local>"));
    assert!(host_matches_no_proxy("intranet", "localhost;<local>"));
    assert!(!host_matches_no_proxy("imap.gmail.com", "localhost;127.*;*.qq.com;<local>"));
}

#[test]
fn imap_framing_and_host_inference_helpers() {
    assert_eq!(infer_imap_host("alice@gmail.com"), Some("imap.gmail.com"));
    assert_eq!(infer_imap_host("alice@qq.com"), Some("imap.qq.com"));
    assert_eq!(infer_imap_host("alice@163.com"), Some("imap.163.com"));
    assert_eq!(infer_imap_host("alice@outlook.com"), Some("outlook.office365.com"));
    assert_eq!(infer_imap_host("alice@example.org"), None);

    assert_eq!(parse_trailing_literal_len("* 1 FETCH (BODY[TEXT] {1234}"), Some(1234));
    assert_eq!(parse_trailing_literal_len("A0001 OK FETCH completed"), None);
    assert_eq!(parse_uidvalidity("* OK [UIDVALIDITY 654321] UIDs valid"), Some(654321));
    assert_eq!(parse_search_uids("* SEARCH 12 45 99"), vec![12, 45, 99]);
    assert_eq!(
        format_imap_since_date(NaiveDate::from_ymd_opt(2026, 12, 30).unwrap()),
        "30-Dec-2026"
    );
}

#[test]
fn rfc2047_mime_and_date_extraction() {
    // "=?UTF-8?B?5oKo55qE?=" -> "您的"
    assert_eq!(decode_rfc2047_words("=?UTF-8?B?5oKo55qE?= Google One"), "您的 Google One");
    assert_eq!(
        decode_rfc2047_words("=?UTF-8?Q?Your_Google_Play_receipt?="),
        "Your Google Play receipt"
    );

    let html_qp = b"<div>Google AI Ultra</div><p>=E4=B8=8B=E6=AC=A1=E7=BB=AD=E8=B4=B9=E6=97=A5=E6=9C=9F=EF=BC=9A2027=E5=B9=B41=E6=9C=8822=E6=97=A5</p>";
    let decoded = decode_mime_body(html_qp, "text/html; charset=utf-8", "quoted-printable");
    assert!(decoded.contains("Google AI Ultra"));
    assert!(decoded.contains("下次续费日期：2027年1月22日"));

    let dates = extract_all_dates("Order Dec 22, 2026; renews 22 Jan 2027 or 2027/02/28 and 2027年3月31日");
    assert_eq!(
        dates,
        vec![
            NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
            NaiveDate::from_ymd_opt(2027, 1, 22).unwrap(),
            NaiveDate::from_ymd_opt(2027, 2, 28).unwrap(),
            NaiveDate::from_ymd_opt(2027, 3, 31).unwrap(),
        ]
    );
    assert!(parse_email_timestamp("Tue, 22 Dec 2026 08:15:00 +0000").is_some());
    assert!(parse_email_timestamp("30-Dec-2026 14:20:00 +0800").is_some());
}

#[test]
fn parses_english_chinese_japanese_and_forwarded_google_ai_emails() {
    let primary = make_agy_target("primary@gmail.com", "antigravity.1111111111", "Google AI Ultra");
    let sub_a = make_agy_target("sub.a@gmail.com", "antigravity.2222222222", "Google AI Ultra");
    let sub_b = make_agy_target("sub.b@gmail.com", "antigravity.3333333333", "Google AI Pro");
    let known = vec![primary.clone(), sub_a.clone(), sub_b.clone()];

    // 1) English direct receipt with explicit auto-renew date
    let en_hdr = b"From: Google Play <googleplay-noreply@google.com>\r\nTo: primary@gmail.com\r\nSubject: Your Google Play Order Receipt from Dec 22, 2026\r\nDate: Tue, 22 Dec 2026 10:00:00 +0000\r\nContent-Type: text/plain; charset=utf-8\r\n";
    let en_body = b"Thank you.\nItem: Google AI Ultra (Monthly)\nOrder date: Dec 22, 2026\nAuto-renews on Jan 22, 2027\n";
    let ev1 = parse_google_billing_email(en_hdr, en_body, None, 10, Some("primary@gmail.com"), &known)
        .expect("en receipt");
    assert_eq!(ev1.canonical_key, primary.canonical_key);
    assert_eq!(ev1.active_until, NaiveDate::from_ymd_opt(2027, 1, 22).unwrap());
    assert_eq!(ev1.renew_cycle, "monthly");

    // 2) Chinese forwarded cancellation email inside primary inbox -> attributes to sub_a, NOT primary!
    let zh_hdr = b"From: Google Play <googleplay-noreply@google.com>\r\nTo: primary@gmail.com\r\nX-Forwarded-For: sub.a@gmail.com primary@gmail.com\r\nSubject: =?UTF-8?B?5oKo55qE?=\x20Google Play =?UTF-8?B?6K6i6ZiF5bey5Y+W5raI?=\r\nDate: Thu, 24 Dec 2026 12:00:00 +0800\r\nContent-Type: text/plain; charset=utf-8\r\n";
    let zh_body = "您已取消 Google AI Ultra 订阅。\n您的订阅将在 2027年1月19日 到期，不会自动续订。\n".as_bytes();
    let ev2 = parse_google_billing_email(zh_hdr, zh_body, None, 11, Some("primary@gmail.com"), &known)
        .expect("zh forwarded cancel");
    assert_eq!(ev2.canonical_key, sub_a.canonical_key);
    assert_eq!(ev2.active_until, NaiveDate::from_ymd_opt(2027, 1, 19).unwrap());
    assert_eq!(ev2.renew_cycle, "none");
    assert_eq!(ev2.event_kind, "canceled");

    // 3) Japanese receipt without explicit next-billing date -> rolls order date +1 month
    let ja_hdr = b"From: Google Play <googleplay-noreply@google.com>\r\nDelivered-To: sub.b@gmail.com\r\nTo: primary@gmail.com\r\nSubject: Google Play Order Receipt\r\nDate: Fri, 25 Dec 2026 09:00:00 +0900\r\nContent-Type: text/plain; charset=utf-8\r\n";
    let ja_body = "Google Play のご注文明細\n商品: Google AI Pro\nご注文日: 2026年12月25日\n定期購入 (毎月)\n".as_bytes();
    let ev3 = parse_google_billing_email(ja_hdr, ja_body, None, 12, Some("primary@gmail.com"), &known)
        .expect("ja receipt");
    assert_eq!(ev3.canonical_key, sub_b.canonical_key);
    assert_eq!(ev3.active_until, NaiveDate::from_ymd_opt(2027, 1, 25).unwrap());
    assert_eq!(ev3.renew_cycle, "monthly");

    // 4) Unrelated Google Play purchase (not Google AI / Google One) is ignored
    let noise_hdr = b"From: Google Play <googleplay-noreply@google.com>\r\nTo: primary@gmail.com\r\nSubject: Your Google Play Order Receipt\r\nDate: Sat, 26 Dec 2026 10:00:00 +0000\r\n";
    let noise_body = b"Item: YouTube Premium Monthly\nAuto-renews on Jan 26, 2027\n";
    assert!(
        parse_google_billing_email(noise_hdr, noise_body, None, 13, Some("primary@gmail.com"), &known)
            .is_none()
    );
}

#[test]
fn latest_event_wins_and_respects_newer_manual_override() {
    let sub_a = make_agy_target("sub.a@gmail.com", "antigravity.2222222222", "Google AI Ultra");
    let known = vec![sub_a.clone()];
    let mut settings = AppSettings::default();
    let now = Utc.with_ymd_and_hms(2026, 12, 30, 12, 0, 0).unwrap();

    // Receipt on Dec 19 (monthly) followed by cancellation on Dec 21 (none) -> cancel wins.
    let e_buy = parse_google_billing_email(
        b"From: googleplay-noreply@google.com\r\nTo: sub.a@gmail.com\r\nSubject: Your Google Play Order Receipt\r\nDate: Sat, 19 Dec 2026 08:00:00 +0000\r\n",
        b"Google AI Ultra\nAuto-renews on Jan 19, 2027\n",
        None,
        1,
        Some("sub.a@gmail.com"),
        &known,
    )
    .unwrap();
    let e_cancel = parse_google_billing_email(
        b"From: googleplay-noreply@google.com\r\nTo: sub.a@gmail.com\r\nSubject: Your Google Play subscription has been canceled\r\nDate: Mon, 21 Dec 2026 08:00:00 +0000\r\n",
        b"Your subscription to Google AI Ultra has been canceled. Access until Jan 19, 2027.\n",
        None,
        2,
        Some("sub.a@gmail.com"),
        &known,
    )
    .unwrap();

    let (mutated, summaries) =
        apply_mail_sync_events(&mut settings, vec![e_buy.clone(), e_cancel.clone()], false, false, now);
    assert!(mutated);
    assert_eq!(summaries.len(), 1);
    assert!(summaries[0].applied);
    let stored = settings.account_subscriptions.get(&sub_a.canonical_key).unwrap();
    assert_eq!(stored.active_until, "2027-01-19");
    assert_eq!(stored.renew_cycle, "none");
    assert_eq!(stored.source.as_deref(), Some(SUBSCRIPTION_SOURCE_MAIL_SYNC));

    // User manually overrides on Dec 25 -> an older Dec 21 email must NOT clobber unless force=true.
    settings
        .set_manual_subscription(
            &sub_a.canonical_key,
            &[],
            "2027-02-19",
            "monthly",
            Some("2026-12-25T10:00:00Z".into()),
        )
        .unwrap();
    assert_eq!(
        settings.account_subscriptions[&sub_a.canonical_key].source.as_deref(),
        Some(SUBSCRIPTION_SOURCE_MANUAL)
    );

    let (mutated2, summaries2) =
        apply_mail_sync_events(&mut settings, vec![e_cancel.clone()], false, false, now);
    assert!(!mutated2);
    assert!(!summaries2[0].applied);
    assert_eq!(summaries2[0].skipped_reason.as_deref(), Some("newer_manual_override"));
    assert_eq!(settings.account_subscriptions[&sub_a.canonical_key].active_until, "2027-02-19");

    // Force overrides even when manual timestamp is newer.
    let (mutated3, summaries3) =
        apply_mail_sync_events(&mut settings, vec![e_cancel], false, true, now);
    assert!(mutated3);
    assert!(summaries3[0].applied);
    assert_eq!(settings.account_subscriptions[&sub_a.canonical_key].active_until, "2027-01-19");
}

#[test]
fn dpapi_vault_and_fixture_sync_round_trip() {
    let dir = std::env::temp_dir().join(format!("ztb-mail-sync-test-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = AppPaths::for_data_dir(dir.clone());
    let now = Utc.with_ymd_and_hms(2026, 12, 30, 12, 0, 0).unwrap();

    let summary = configure_mail_sync_account(
        &paths,
        MailSyncConfigureInput {
            email: Some("primary@gmail.com".into()),
            password: Some("abcd efgh ijkl mnop".into()),
            proxy: Some("127.0.0.1:7897".into()),
            ..Default::default()
        },
        now,
    )
    .unwrap();
    assert_eq!(summary.host, "imap.gmail.com");
    assert_eq!(summary.port, 993);
    assert_eq!(summary.proxy, "http://127.0.0.1:7897");
    assert!(summary.has_password);
    assert!(!summary.label.contains("primary@gmail.com"));

    // Updating proxy without password keeps existing password intact.
    let updated = configure_mail_sync_account(
        &paths,
        MailSyncConfigureInput {
            id: Some(summary.id.clone()),
            proxy: Some("direct".into()),
            ..Default::default()
        },
        now,
    )
    .unwrap();
    assert_eq!(updated.proxy, "direct");
    let raw_accounts = read_mail_sync_accounts(&paths).unwrap();
    assert_eq!(raw_accounts.len(), 1);
    assert_eq!(raw_accounts[0].password, "abcd efgh ijkl mnop");

    // Seed quota-cache.json with a known AGY account and run fixture sync.
    let id_hash = hash_usage_identity(Some("ultra.user@gmail.com")).unwrap();
    let quota_cache = serde_json::json!({
        "capturedAt": "2026-12-30T10:00:00Z",
        "cards": [{
            "provider": "antigravity",
            "key": "antigravity.aaaaaaaaaa",
            "selector": "antigravity.aaaaaaaaaa",
            "label": "u***r@gmail.com",
            "badge": "Google AI Ultra",
            "identityHash": id_hash,
            "windows": []
        }]
    });
    std::fs::write(paths.quota_cache_path(), serde_json::to_vec(&quota_cache).unwrap()).unwrap();

    let eml_dir = dir.join("eml");
    std::fs::create_dir_all(&eml_dir).unwrap();
    std::fs::write(
        eml_dir.join("01-receipt.eml"),
        "From: googleplay-noreply@google.com\r\nTo: primary@gmail.com\r\nX-Forwarded-For: ultra.user@gmail.com primary@gmail.com\r\nSubject: Your Google Play Order Receipt\r\nDate: Tue, 22 Dec 2026 08:00:00 +0000\r\n\r\nItem: Google AI Ultra\r\nAuto-renews on Jan 22, 2027\r\n",
    )
    .unwrap();

    let mut settings = AppSettings::default();
    let (mutated, report) = run_mail_sync_from_fixture(
        &paths,
        &mut settings,
        &eml_dir,
        Some("primary@gmail.com"),
        false,
        false,
        now,
    )
    .unwrap();
    assert!(mutated);
    assert_eq!(report.updated_accounts, 1);
    let key = format!("antigravity:id:{id_hash}");
    assert_eq!(settings.account_subscriptions[&key].active_until, "2027-01-22");
    assert_eq!(settings.account_subscriptions[&key].renew_cycle, "monthly");

    let (removed, remaining) = remove_mail_sync_accounts(&paths, Some(&summary.id), false).unwrap();
    assert_eq!((removed, remaining), (1, 0));
    assert!(!paths.mail_sync_vault_path().exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mail_sync_security_redaction_dedup_imap_sections_and_charsets() {
    // 1) Proxy credential redaction in summary() and HTTPS proxy parsing.
    assert_eq!(
        redact_proxy_userinfo("http://alice:s3cr3t@127.0.0.1:7897"),
        "http://***@127.0.0.1:7897"
    );
    assert_eq!(
        redact_proxy_userinfo("https://user:pass@proxy.corp.local:8443/path"),
        "https://***@proxy.corp.local:8443/path"
    );
    assert_eq!(redact_proxy_userinfo("http://127.0.0.1:7897"), "http://127.0.0.1:7897");
    assert_eq!(redact_proxy_userinfo("auto"), "auto");

    let https_ep = parse_proxy_endpoint("https://proxy.corp.local:8443").unwrap();
    assert!(https_ep.use_tls);
    assert_eq!(https_ep.port, 8443);
    assert_eq!(parse_proxy_endpoint("https://proxy.corp.local").unwrap().port, 443);
    assert!(parse_proxy_endpoint("socks5://127.0.0.1:1080").is_err());

    // 2) Duplicate ID prevention on `--id <A> --email <B>` collision + redacted proxy summary.
    let dir = std::env::temp_dir().join(format!(
        "ztb-mail-sync-sec-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = AppPaths::for_data_dir(dir.clone());
    let now = Utc.with_ymd_and_hms(2026, 12, 30, 12, 0, 0).unwrap();
    let acc_a = configure_mail_sync_account(
        &paths,
        MailSyncConfigureInput {
            email: Some("first@gmail.com".into()),
            password: Some("pw-a".into()),
            proxy: Some("http://user:topsecret@127.0.0.1:7897".into()),
            ..Default::default()
        },
        now,
    )
    .unwrap();
    assert_eq!(acc_a.proxy, "http://***@127.0.0.1:7897");
    assert!(!acc_a.proxy.contains("topsecret"));
    let _acc_b = configure_mail_sync_account(
        &paths,
        MailSyncConfigureInput {
            email: Some("second@gmail.com".into()),
            password: Some("pw-b".into()),
            ..Default::default()
        },
        now,
    )
    .unwrap();
    let err = configure_mail_sync_account(
        &paths,
        MailSyncConfigureInput {
            id: Some(acc_a.id.clone()),
            email: Some("second@gmail.com".into()),
            ..Default::default()
        },
        now,
    )
    .unwrap_err();
    assert_eq!(err.code, "duplicate_account");
    assert_eq!(read_mail_sync_accounts(&paths).unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&dir);

    // 3) UTF-8 safe truncation in `sanitize_imap_err` (Chinese characters crossing byte 160).
    let long_zh = format!("A0001 NO {}", "邮箱认证失败请检查应用专用密码".repeat(12));
    let sanitized = sanitize_imap_err(&long_zh);
    assert!(sanitized.ends_with("..."));
    assert!(sanitized.len() <= 163);

    // 4) Strict RFC-5322 From: sender verification rejects display-name, suffix-domain, & body spoofs.
    assert!(is_trusted_google_sender("Google Play <googleplay-noreply@google.com>"));
    assert!(is_trusted_google_sender("payments-noreply@google.com"));
    assert!(!is_trusted_google_sender("\"googleplay-noreply@google.com\" <attacker@evil.com>"));
    assert!(!is_trusted_google_sender("billing@google.com.evil.tld"));
    assert!(!is_trusted_google_sender("googleplay-noreply@notgoogle.com"));
    assert!(!is_trusted_google_sender("Google <legit@google.com>, Attacker <x@evil.com>"));

    let target = make_agy_target("victim@gmail.com", "antigravity.9999999999", "Google AI Ultra");
    let spoof_hdr = b"From: \"googleplay-noreply@google.com\" <phish@evil.com>\r\nTo: victim@gmail.com\r\nSubject: Your Google Play subscription has been canceled\r\nDate: Tue, 22 Dec 2026 10:00:00 +0000\r\n";
    let spoof_body = b"googleplay-noreply@google.com\nYour Google AI Ultra subscription has been canceled. Access until Jan 01, 2027.\n";
    assert!(
        parse_google_billing_email(
            spoof_hdr,
            spoof_body,
            None,
            99,
            Some("victim@gmail.com"),
            std::slice::from_ref(&target),
        )
        .is_none()
    );

    // 5) FETCH literal section matching: single BODY[TEXT] literal when HEADER is NIL stays in raw_body!
    let fetch_only_body = ImapResponseItem {
        line: "* 1 FETCH (UID 42 INTERNALDATE \"30-Dec-2026 14:20:00 +0800\" BODY[HEADER.FIELDS (FROM)] NIL BODY[TEXT]<0> {11} )".into(),
        literals: vec![ImapLiteral {
            prefix: "* 1 FETCH (UID 42 INTERNALDATE \"30-Dec-2026 14:20:00 +0800\" BODY[HEADER.FIELDS (FROM)] NIL BODY[TEXT]<0> {11}".into(),
            data: b"hello world".to_vec(),
        }],
    };
    let parsed_msg = parse_fetch_item(fetch_only_body).unwrap();
    assert_eq!(parsed_msg.uid, 42);
    assert!(parsed_msg.raw_headers.is_empty());
    assert_eq!(parsed_msg.raw_body, b"hello world");

    // 6) Multipart stub `text/plain` falls back to `text/html` billing dates.
    let mp = concat!(
        "--b1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nView this receipt in HTML.\r\n",
        "--b1\r\nContent-Type: text/html; charset=utf-8\r\n\r\n",
        "<div>Google AI Ultra</div><p>Auto-renews on Jan 28, 2027</p>\r\n",
        "--b1--\r\n"
    );
    let mp_hdr = b"From: Google Play <googleplay-noreply@google.com>\r\nTo: victim@gmail.com\r\nSubject: Your Google Play Order Receipt\r\nDate: Tue, 22 Dec 2026 10:00:00 +0000\r\nContent-Type: multipart/alternative; boundary=\"b1\"\r\n";
    let ev = parse_google_billing_email(mp_hdr, mp.as_bytes(), None, 7, Some("victim@gmail.com"), &[target])
        .expect("multipart html fallback");
    assert_eq!(ev.active_until, NaiveDate::from_ymd_opt(2027, 1, 28).unwrap());

    // 7) Non-UTF-8 charsets (GBK & ISO-8859-1) decode without mojibake.
    // GBK bytes for "您的订单": 0xC4 0xFA 0xB5 0xC4 0xB6 0xA9 0xB5 0xA5
    let gbk_bytes = [0xC4u8, 0xFA, 0xB5, 0xC4, 0xB6, 0xA9, 0xB5, 0xA5];
    assert_eq!(decode_bytes_with_charset(&gbk_bytes, Some("gbk")), "您的订单");
    // ISO-8859-1 "café"
    assert_eq!(decode_bytes_with_charset(&[b'c', b'a', b'f', 0xE9], Some("iso-8859-1")), "café");
    // RFC 2047 GBK base64 encoded word
    assert_eq!(decode_rfc2047_words("=?GBK?B?xPq1xLaptaU=?= Google"), "您的订单 Google");
}
