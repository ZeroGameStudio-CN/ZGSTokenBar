use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::PRODUCT_VERSION;

const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/ZeroGameStudio-CN/ZGSTokenBar/releases/latest";
const TRUSTED_RELEASE_PREFIX: &str = "https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/";
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseUpdateInfo {
    pub version: String,
    pub tag_name: String,
    pub page_url: String,
    pub package_url: String,
    pub checksums_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer(pub u32, pub u32, pub u32);

pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim().strip_prefix('v').or_else(|| raw.trim().strip_prefix('V')).unwrap_or(raw.trim());
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer(major, minor, patch))
}

fn is_trusted_release_url(url: &str, prefix: &str) -> bool {
    url.starts_with(prefix) && !url.contains("..") && !url.chars().any(char::is_whitespace)
}

/// Parse GitHub `/releases/latest` payload against `current_version` with strict URL & asset checks.
pub fn parse_latest_release(body: &Value, current_version: &str) -> Option<ReleaseUpdateInfo> {
    let current = parse_semver(current_version)?;
    if body.get("draft").and_then(|v| v.as_bool()) == Some(true)
        || body.get("prerelease").and_then(|v| v.as_bool()) == Some(true)
    {
        return None;
    }
    let tag_name = body.get("tag_name").and_then(|v| v.as_str())?.trim();
    if !(tag_name.starts_with('v') || tag_name.starts_with('V')) {
        return None;
    }
    let next = parse_semver(tag_name)?;
    if next <= current {
        return None;
    }
    let page_url = body.get("html_url").and_then(|v| v.as_str())?.trim();
    if !is_trusted_release_url(page_url, TRUSTED_RELEASE_PREFIX) {
        return None;
    }
    let version_str = format!("{}.{}.{}", next.0, next.1, next.2);
    let expected_pkg = format!("ZGSTokenBar-Portable-v{version_str}.zip");
    let expected_sha = format!("ZGSTokenBar-v{version_str}-SHA256.txt");
    let download_prefix = format!("{TRUSTED_RELEASE_PREFIX}download/{tag_name}/");

    let mut package_url: Option<String> = None;
    let mut checksums_url: Option<String> = None;
    for asset in body.get("assets").and_then(|v| v.as_array())? {
        let Some(name) = asset.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(url) = asset
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .map(str::trim)
        else {
            continue;
        };
        if !is_trusted_release_url(url, &download_prefix) {
            continue;
        }
        if name == expected_pkg {
            package_url = Some(url.to_string());
        } else if name == expected_sha {
            checksums_url = Some(url.to_string());
        }
    }

    Some(ReleaseUpdateInfo {
        version: version_str,
        tag_name: tag_name.to_string(),
        page_url: page_url.to_string(),
        package_url: package_url?,
        checksums_url: checksums_url?,
    })
}

/// Non-blocking bounded check against GitHub Releases latest endpoint.
pub async fn check_latest_release() -> Option<ReleaseUpdateInfo> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .user_agent(format!("ZGSTokenBar/{PRODUCT_VERSION}"))
        .build()
        .ok()?;
    let resp = client
        .get(LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if resp.content_length().is_some_and(|n| n > MAX_RESPONSE_BYTES as u64) {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return None;
    }
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    parse_latest_release(&val, PRODUCT_VERSION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_newer_signed_release_and_rejects_untrusted_or_older() {
        let ok_body = json!({
            "tag_name": "v3.1.0",
            "html_url": "https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/tag/v3.1.0",
            "assets": [
                {
                    "name": "ZGSTokenBar-Portable-v3.1.0.zip",
                    "browser_download_url": "https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/download/v3.1.0/ZGSTokenBar-Portable-v3.1.0.zip"
                },
                {
                    "name": "ZGSTokenBar-v3.1.0-SHA256.txt",
                    "browser_download_url": "https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/download/v3.1.0/ZGSTokenBar-v3.1.0-SHA256.txt"
                }
            ]
        });
        let info = parse_latest_release(&ok_body, "3.0.0").expect("newer release parsed");
        assert_eq!(info.version, "3.1.0");
        assert!(parse_latest_release(&ok_body, "3.1.0").is_none());
        assert!(parse_latest_release(&ok_body, "3.2.0").is_none());

        let bad_host = json!({
            "tag_name": "v3.2.0",
            "html_url": "https://evil.example/releases/tag/v3.2.0",
            "assets": []
        });
        assert!(parse_latest_release(&bad_host, "3.0.0").is_none());
    }
}
