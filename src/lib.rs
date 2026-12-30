
//! youtube_core: YouTube Data API v3 client library.
//!
//! OAuth desktop flow (PKCE) and resumable uploads implemented by hand
//! over ureq/rustls; there is no official YouTube SDK for Rust. Every
//! operation returns `serde_json::Value` so the CLI, a ThowiShell
//! plugin, or any other Rust project can consume the same surface.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::error::Error;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type Result<T> = std::result::Result<T, YtError>;

/// Typed error with a stable machine-readable `code`, so scripts and
/// plugins can branch on the failure kind (quota, auth, not found...)
/// instead of parsing message text. `message` is human-readable and
/// clear about what happened; `hint` says what to do next when there
/// is a known remedy; `retryable` tells callers whether retrying
/// later can succeed.
#[derive(Debug, Clone)]
pub struct YtError {
    pub code: String,
    pub message: String,
    pub http_status: Option<u16>,
    pub reason: Option<String>,
    pub retryable: bool,
    pub hint: Option<String>,
    /// Original message from Google's API, verbatim, when present.
    pub api_message: Option<String>,
    /// Structured extra data (e.g. the dry-run validation report).
    pub details: Option<Value>,
}

impl YtError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        YtError {
            code: code.to_string(),
            message: message.into(),
            http_status: None,
            reason: None,
            retryable: false,
            hint: None,
            api_message: None,
            details: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn retryable(mut self) -> Self {
        self.retryable = true;
        self
    }

    /// JSON shape used by the CLI `--json` error envelope.
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "message": self.message,
            "http_status": self.http_status,
            "reason": self.reason,
            "retryable": self.retryable,
            "hint": self.hint,
            "api_message": self.api_message,
            "details": self.details,
        })
    }
}

impl std::fmt::Display for YtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl Error for YtError {}

impl From<&str> for YtError {
    fn from(message: &str) -> Self {
        YtError::new("api_error", message)
    }
}

impl From<String> for YtError {
    fn from(message: String) -> Self {
        YtError::new("api_error", message)
    }
}

impl From<std::io::Error> for YtError {
    fn from(e: std::io::Error) -> Self {
        YtError::new("io_error", e.to_string())
    }
}

impl From<serde_json::Error> for YtError {
    fn from(e: serde_json::Error) -> Self {
        YtError::new("invalid_response", format!("invalid JSON from Google: {e}"))
    }
}

const API_BASE: &str = "https://www.googleapis.com/youtube/v3";
const UPLOAD_BASE: &str = "https://www.googleapis.com/upload/youtube/v3";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const SCOPE: &str = "https://www.googleapis.com/auth/youtube.force-ssl";
pub const ANALYTICS_SCOPE: &str =
    "https://www.googleapis.com/auth/yt-analytics.readonly";
pub const ANALYTICS_MONETARY_SCOPE: &str =
    "https://www.googleapis.com/auth/yt-analytics-monetary.readonly";
/// Scopes requested by default. Analytics needs a one-time
/// reauthorization for profiles authorized before 0.3.0.
pub const SCOPES: &str = "https://www.googleapis.com/auth/youtube.force-ssl https://www.googleapis.com/auth/yt-analytics.readonly";
const ANALYTICS_BASE: &str = "https://youtubeanalytics.googleapis.com/v2";
pub const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1:8765/";
const CHUNK_SIZE: u64 = 8 * 1024 * 1024;
const MAX_RETRIES: u32 = 5;

fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(YtError::new("invalid_argument", msg))
}

fn err_code<T>(code: &str, msg: impl Into<String>) -> Result<T> {
    Err(YtError::new(code, msg))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ring is deliberate: static musl builds, same provider as modal-rs.
#[allow(deprecated)]
fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Default config directory: `YOUTUBE_CLI_HOME`, else
/// `~/.config/youtube-cli` (`%APPDATA%\youtube-cli` on Windows).
pub fn default_config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("YOUTUBE_CLI_HOME") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("youtube-cli");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".config").join("youtube-cli")
}

pub fn validate_profile(profile: &str) -> Result<()> {
    let ok = !profile.is_empty()
        && profile.len() <= 64
        && profile
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        err(format!(
            "invalid profile '{profile}': use letters, digits, '-' or '_'"
        ))
    }
}

pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn base64url(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[n as usize & 63] as char);
        }
    }
    out
}

fn random_token(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf)
        .map_err(|e| YtError::new("io_error", format!("random source failed: {e}")))?;
    Ok(base64url(&buf))
}

/// Extract `(code, state)` from a bare code or a full redirect URL/path.
pub fn parse_auth_input(input: &str) -> Result<(String, Option<String>)> {
    let input = input.trim();
    if input.is_empty() {
        return err("empty authorization code");
    }
    let looks_like_url = input.contains("://") || input.starts_with('/');
    if !looks_like_url && !input.contains("code=") && !input.contains("error=") {
        return Ok((input.to_string(), None));
    }
    let query = input.split('?').nth(1).unwrap_or(input);
    let query = query.split('#').next().unwrap_or(query);
    let mut params: HashMap<String, String> = HashMap::new();
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            params.insert(percent_decode(k), percent_decode(v));
        }
    }
    if let Some(e) = params.get("error") {
        return err(format!("Google returned an authorization error: {e}"));
    }
    match params.get("code") {
        Some(code) if !code.is_empty() => Ok((code.clone(), params.get("state").cloned())),
        _ => err("no 'code' parameter found in the redirect URL"),
    }
}

/// Next upload offset from a `Range: bytes=0-123` header value.
pub fn parse_range_next(range: &str) -> Option<u64> {
    let (_, end) = range.trim().strip_prefix("bytes=")?.split_once('-')?;
    end.trim().parse::<u64>().ok().map(|e| e + 1)
}

pub fn mime_from_extension(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "3gp" => "video/3gpp",
        "mpg" | "mpeg" => "video/mpeg",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        _ => "application/octet-stream",
    }
}

fn chmod_600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn write_private(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    chmod_600(path);
    Ok(())
}

fn write_json_private(path: &Path, value: &Value) -> Result<()> {
    write_private(path, serde_json::to_string_pretty(value)?.as_bytes())
}

fn read_json(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path)
        .map_err(|e| YtError::new("io_error", format!("cannot read {}: {e}", path.display())))?;
    serde_json::from_str(&text)
        .map_err(|e| YtError::new("invalid_config", format!("invalid JSON in {}: {e}", path.display())))
}

fn api_error(status: u16, body: &str) -> YtError {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        let e = &v["error"];
        let message = e["message"].as_str().unwrap_or("");
        let mut reason = e["errors"][0]["reason"].as_str().unwrap_or("").to_string();
        if reason.is_empty() {
            // googleapis style (Analytics API): error.status + details[]
            if let Some(details) = e["details"].as_array() {
                for d in details {
                    if let Some(r) = d["reason"].as_str() {
                        reason = r.to_string();
                        break;
                    }
                }
            }
            if reason.is_empty() {
                reason = e["status"].as_str().unwrap_or("").to_string();
            }
        }
        let reason = reason.as_str();
        if !message.is_empty() {
            let (code, clear, hint, retryable) = match reason {
                "quotaExceeded" | "dailyLimitExceeded" => (
                    "quota_exceeded",
                    "the daily YouTube API quota for this Google Cloud project is used up"
                        .to_string(),
                    Some(
                        "Quota resets at midnight Pacific. Retrying before then will not help; uploads (100/day) and search (100/day) have their own buckets."
                            .to_string(),
                    ),
                    false,
                ),
                "uploadLimitExceeded" => (
                    "upload_limit_exceeded",
                    "the channel hit YouTube's upload limit".to_string(),
                    Some(
                        "This is a per-channel upload limit, not API quota and not a file problem. Wait and try again later; verifying the channel raises limits."
                            .to_string(),
                    ),
                    false,
                ),
                "ACCESS_TOKEN_SCOPE_INSUFFICIENT" => (
                    "insufficient_scope",
                    "the stored authorization does not include the scope this operation needs"
                        .to_string(),
                    Some(
                        "Re-authorize once (`auth url` + `auth complete`, or `auth login`) to grant the analytics scope added in 0.3.0."
                            .to_string(),
                    ),
                    false,
                ),
                "rateLimitExceeded" | "userRateLimitExceeded" => (
                    "rate_limited",
                    "YouTube rate limit hit; too many requests in a short window".to_string(),
                    Some("Wait a bit and retry with backoff.".to_string()),
                    true,
                ),
                "authError" | "unauthorized" => (
                    "unauthorized",
                    "YouTube rejected the authorization".to_string(),
                    Some("Authorize again with `youtube-cli auth login`.".to_string()),
                    false,
                ),
                "insufficientPermissions"
                    if message.to_ascii_lowercase().contains("insufficient authentication scopes") =>
                (
                    "insufficient_scope",
                    "the stored authorization does not include the scope this operation needs"
                        .to_string(),
                    Some(
                        "Re-authorize once (`auth url` + `auth complete`, or `auth login`) to grant the analytics scope added in 0.3.0."
                            .to_string(),
                    ),
                    false,
                ),
                "forbidden" | "commentsDisabled" | "insufficientPermissions" => (
                    "forbidden",
                    format!("YouTube forbids this operation: {message}"),
                    None,
                    false,
                ),
                "notFound" | "videoNotFound" | "commentNotFound" => (
                    "not_found",
                    format!("not found: {message}"),
                    None,
                    false,
                ),
                _ if status == 404 => ("not_found", message.to_string(), None, false),
                _ if status == 400 => ("invalid_request", message.to_string(), None, false),
                _ if status >= 500 => (
                    "api_unavailable",
                    format!("YouTube API server error {status}: {message}"),
                    Some("Transient Google-side failure; retry later.".to_string()),
                    true,
                ),
                _ => (
                    "api_error",
                    format!("YouTube API error {status}: {message}"),
                    None,
                    false,
                ),
            };
            let mut error = YtError::new(code, clear);
            error.api_message = Some(message.to_string());
            error.http_status = Some(status);
            if !reason.is_empty() {
                error.reason = Some(reason.to_string());
            }
            error.retryable = retryable;
            error.hint = hint;
            return error;
        }
        if let Some(desc) = e.as_str() {
            let detail = v["error_description"].as_str().unwrap_or("");
            let code = if desc == "invalid_grant" {
                "auth_expired"
            } else {
                "oauth_error"
            };
            let mut error = YtError::new(
                code,
                format!("Google OAuth error {status}: {desc} {detail}")
                    .trim()
                    .to_string(),
            );
            error.http_status = Some(status);
            error.reason = Some(desc.to_string());
            return error;
        }
    }
    let snippet: String = body.chars().take(300).collect();
    let mut error = YtError::new(
        if status >= 500 {
            "api_unavailable"
        } else {
            "api_error"
        },
        format!("HTTP {status}: {snippet}"),
    );
    error.http_status = Some(status);
    error.retryable = status >= 500;
    error
}

#[derive(Debug, Clone, Default)]
pub struct UploadOptions {
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    /// None = profile default, else 22 (People & Blogs).
    pub category_id: Option<String>,
    /// None = profile default, else private.
    pub privacy: Option<String>,
    pub made_for_kids: Option<bool>,
    pub notify_subscribers: Option<bool>,
    /// Optional custom thumbnail image (JPEG/PNG). Over 2 MB it is
    /// compressed automatically when a local tool can do it.
    pub thumbnail: Option<PathBuf>,
    /// snippet.defaultLanguage (BCP-47, e.g. "es").
    pub language: Option<String>,
    /// snippet.defaultAudioLanguage.
    pub audio_language: Option<String>,
    /// status.publishAt (RFC3339, future). Privacy stays private
    /// until that moment.
    pub publish_at: Option<String>,
    /// status.containsSyntheticMedia (altered/AI content disclosure).
    pub synthetic_media: Option<bool>,
    /// status.hasPaidProductPlacement.
    pub paid_promotion: Option<bool>,
    /// Add the uploaded video to this playlist.
    pub playlist_id: Option<String>,
    /// Poll processing status up to this many seconds after upload.
    pub wait_processed_secs: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct VideoUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub category_id: Option<String>,
    pub privacy: Option<String>,
    pub made_for_kids: Option<bool>,
    pub language: Option<String>,
    pub audio_language: Option<String>,
    pub publish_at: Option<String>,
    pub synthetic_media: Option<bool>,
    pub paid_promotion: Option<bool>,
}


/// Per-profile upload defaults, stored in
/// `profiles/<profile>/defaults.json`. Every field is optional;
/// explicit command options always win.
#[derive(Debug, Clone, Default)]
pub struct ProfileDefaults {
    pub language: Option<String>,
    pub audio_language: Option<String>,
    pub category_id: Option<String>,
    pub privacy: Option<String>,
    pub made_for_kids: Option<bool>,
    pub notify_subscribers: Option<bool>,
}

impl ProfileDefaults {
    pub fn to_json(&self) -> Value {
        json!({
            "language": self.language,
            "audio_language": self.audio_language,
            "category_id": self.category_id,
            "privacy": self.privacy,
            "made_for_kids": self.made_for_kids,
            "notify_subscribers": self.notify_subscribers,
        })
    }

    fn from_json(v: &Value) -> Self {
        Self {
            language: v["language"].as_str().map(|s| s.to_string()),
            audio_language: v["audio_language"].as_str().map(|s| s.to_string()),
            category_id: v["category_id"].as_str().map(|s| s.to_string()),
            privacy: v["privacy"].as_str().map(|s| s.to_string()),
            made_for_kids: v["made_for_kids"].as_bool(),
            notify_subscribers: v["notify_subscribers"].as_bool(),
        }
    }

    fn validate(&self) -> Result<()> {
        if let Some(l) = &self.language {
            validate_language(l)?;
        }
        if let Some(l) = &self.audio_language {
            validate_language(l)?;
        }
        if let Some(c) = &self.category_id {
            if c.is_empty() || !c.chars().all(|ch| ch.is_ascii_digit()) {
                return err("category must be a numeric YouTube category id (25 = News & Politics)");
            }
        }
        if let Some(p) = &self.privacy {
            if !matches!(p.as_str(), "public" | "unlisted" | "private") {
                return err("privacy must be public, unlisted or private");
            }
        }
        Ok(())
    }
}

/// Options for `videos list` with duplicate-check filters.
#[derive(Debug, Clone)]
pub struct VideosListOptions {
    pub limit: u32,
    pub page_token: Option<String>,
    /// Title/description search inside the own channel (search bucket).
    pub query: Option<String>,
    pub privacy: Option<String>,
    /// date (default) | relevance | title | viewCount
    pub order: String,
}

impl Default for VideosListOptions {
    fn default() -> Self {
        Self {
            limit: 25,
            page_token: None,
            query: None,
            privacy: None,
            order: "date".to_string(),
        }
    }
}

/// Options for the Analytics API report.
#[derive(Debug, Clone, Default)]
pub struct AnalyticsOptions {
    /// overview | daily | traffic | retention | impressions | revenue
    pub preset: Option<String>,
    pub video_id: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub metrics: Option<String>,
    pub dimensions: Option<String>,
    pub filters: Option<String>,
    pub sort: Option<String>,
    pub max_results: Option<u32>,
}

// ---- date helpers (no chrono; civil calendar math) ----

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = ((m + 9) % 12) as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn format_date(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn parse_date_days(s: &str) -> Option<i64> {
    let mut parts = s.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    // Round-trip rejects impossible dates like 2026-02-31.
    if civil_from_days(days) != (y, m, d) {
        return None;
    }
    Some(days)
}

fn nth_weekday_of_month(y: i64, m: u32, weekday: i64, n: i64) -> i64 {
    // weekday: 0 = Sunday. 1970-01-01 (day 0) was a Thursday.
    let first = days_from_civil(y, m, 1);
    let first_wd = (first + 4).rem_euclid(7);
    first + (weekday - first_wd).rem_euclid(7) + (n - 1) * 7
}

/// Pacific calendar date for an epoch second (quota resets at
/// Pacific midnight). US DST: second Sunday of March to first
/// Sunday of November, UTC-7; otherwise UTC-8. The transition
/// hours are approximated at day granularity, which only shifts
/// the counter reset by a few hours twice a year.
pub fn pacific_date(epoch_secs: u64) -> String {
    let days_utc = (epoch_secs / 86400) as i64;
    let (year, _, _) = civil_from_days(days_utc);
    let dst_start = nth_weekday_of_month(year, 3, 0, 2);
    let dst_end = nth_weekday_of_month(year, 11, 0, 1);
    let offset_hours: i64 = if days_utc >= dst_start && days_utc < dst_end {
        -7
    } else {
        -8
    };
    let local = epoch_secs as i64 + offset_hours * 3600;
    format_date(local.div_euclid(86400))
}

/// Parse an RFC3339 timestamp to epoch seconds.
pub fn parse_rfc3339_epoch(s: &str) -> Option<i64> {
    let (date, rest) = s.split_once('T')?;
    let days = parse_date_days(date)?;
    let (time, offset_secs) = if let Some(t) = rest.strip_suffix('Z') {
        (t, 0i64)
    } else {
        let idx = rest.rfind(['+', '-'])?;
        let (t, off) = rest.split_at(idx);
        let sign: i64 = if off.starts_with('-') { -1 } else { 1 };
        let mut parts = off[1..].split(':');
        let oh: i64 = parts.next()?.parse().ok()?;
        let om: i64 = parts.next().unwrap_or("0").parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        (t, sign * (oh * 3600 + om * 60))
    };
    let time = time.split('.').next()?;
    let mut parts = time.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let min: i64 = parts.next()?.parse().ok()?;
    let sec: i64 = parts.next().unwrap_or("0").parse().ok()?;
    if h > 23 || min > 59 || sec > 60 {
        return None;
    }
    Some(days * 86400 + h * 3600 + min * 60 + sec - offset_secs)
}

fn validate_publish_at(value: &str) -> Result<()> {
    match parse_rfc3339_epoch(value) {
        Some(epoch) if epoch > now_secs() as i64 + 60 => Ok(()),
        Some(_) => err(format!(
            "publish_at must be in the future (RFC3339, e.g. 2026-12-31T18:00:00-06:00), got '{value}'"
        )),
        None => err(format!(
            "publish_at must be an RFC3339 timestamp (e.g. 2026-12-31T18:00:00-06:00), got '{value}'"
        )),
    }
}

fn validate_language(value: &str) -> Result<()> {
    let ok = (2..=35).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
        && value.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false);
    if ok {
        Ok(())
    } else {
        err(format!(
            "invalid language '{value}': use a BCP-47 tag like es, es-419 or en-US"
        ))
    }
}

/// YouTube counts tags against a 500-character total, commas included.
pub fn tags_total_chars(tags: &[String]) -> usize {
    if tags.is_empty() {
        0
    } else {
        tags.iter().map(|t| t.chars().count()).sum::<usize>() + tags.len() - 1
    }
}

/// Local quota accounting: (special bucket, units, operation name).
/// Buckets: uploads 100/day, search 100/day, units 10,000/day.
pub fn quota_cost(method: &str, path: &str) -> (Option<&'static str>, u64, &'static str) {
    match (method, path) {
        ("GET", "/search") => (Some("search"), 0, "search.list"),
        ("GET", "/channels") => (None, 1, "channels.list"),
        ("GET", "/videos") => (None, 1, "videos.list"),
        ("PUT", "/videos") => (None, 50, "videos.update"),
        ("DELETE", "/videos") => (None, 50, "videos.delete"),
        ("GET", "/playlistItems") => (None, 1, "playlistItems.list"),
        ("POST", "/playlistItems") => (None, 50, "playlistItems.insert"),
        ("DELETE", "/playlistItems") => (None, 50, "playlistItems.delete"),
        ("GET", "/playlists") => (None, 1, "playlists.list"),
        ("POST", "/playlists") => (None, 50, "playlists.insert"),
        ("PUT", "/playlists") => (None, 50, "playlists.update"),
        ("GET", "/commentThreads") => (None, 1, "commentThreads.list"),
        ("POST", "/commentThreads") => (None, 50, "commentThreads.insert"),
        ("POST", "/comments") => (None, 50, "comments.insert"),
        ("PUT", "/comments") => (None, 50, "comments.update"),
        ("DELETE", "/comments") => (None, 50, "comments.delete"),
        ("POST", "/comments/setModerationStatus") => (None, 50, "comments.moderate"),
        ("GET", "/captions") => (None, 50, "captions.list"),
        ("DELETE", "/captions") => (None, 50, "captions.delete"),
        _ => (None, 1, "other"),
    }
}

/// PNG/JPEG dimensions from the file header, no image dependency.
pub fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32, &'static str)> {
    if bytes.len() >= 24 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return Some((w, h, "png"));
    }
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
                let h = u16::from_be_bytes(bytes[i + 5..i + 7].try_into().ok()?) as u32;
                let w = u16::from_be_bytes(bytes[i + 7..i + 9].try_into().ok()?) as u32;
                return Some((w, h, "jpeg"));
            }
            let len = u16::from_be_bytes(bytes[i + 2..i + 4].try_into().ok()?) as usize;
            if len < 2 {
                return None;
            }
            i += 2 + len;
        }
    }
    None
}

/// Analytics presets: (metrics, dimensions, filters, sort).
fn analytics_preset(
    preset: &str,
    video_id: Option<&str>,
) -> Result<(String, Option<String>, Option<String>, Option<String>)> {
    let video_filter = video_id.map(|id| format!("video=={id}"));
    match preset {
        "overview" => Ok((
            "views,estimatedMinutesWatched,averageViewDuration,averageViewPercentage,subscribersGained,subscribersLost,likes,dislikes,comments,shares".into(),
            None,
            video_filter,
            None,
        )),
        "daily" => Ok((
            "views,estimatedMinutesWatched,averageViewDuration,averageViewPercentage,subscribersGained,subscribersLost".into(),
            Some("day".into()),
            video_filter,
            Some("day".into()),
        )),
        "traffic" => Ok((
            "views,estimatedMinutesWatched".into(),
            Some("insightTrafficSourceType".into()),
            video_filter,
            Some("-views".into()),
        )),
        "retention" => {
            if video_id.is_none() {
                return err("the retention preset needs a video id");
            }
            Ok((
                "audienceWatchRatio,relativeRetentionPerformance".into(),
                Some("elapsedVideoTimeRatio".into()),
                video_filter,
                None,
            ))
        }
        // Impressions/CTR are Studio/Reporting metrics; the Analytics
        // API may reject them. Kept as an explicit preset so the
        // attempt and the raw Google error are visible, not hidden.
        "impressions" => Ok((
            "impressions,impressionClickThroughRate".into(),
            None,
            video_filter,
            None,
        )),
        "revenue" => Ok((
            "estimatedRevenue,estimatedAdRevenue,grossRevenue,cpm,playbackBasedCpm".into(),
            None,
            video_filter,
            None,
        )),
        other => err(format!(
            "unknown analytics preset '{other}': use overview, daily, traffic, retention, impressions or revenue"
        )),
    }
}


/// Upload options after profile defaults are applied.
#[derive(Debug, Clone)]
struct EffectiveUpload {
    title: String,
    description: String,
    tags: Vec<String>,
    category_id: String,
    privacy: String,
    made_for_kids: bool,
    notify_subscribers: bool,
    thumbnail: Option<PathBuf>,
    language: Option<String>,
    audio_language: Option<String>,
    publish_at: Option<String>,
    synthetic_media: Option<bool>,
    paid_promotion: Option<bool>,
    playlist_id: Option<String>,
    wait_processed_secs: Option<u64>,
}

impl EffectiveUpload {
    fn to_json(&self) -> Value {
        json!({
            "title": self.title,
            "description": self.description,
            "tags": self.tags,
            "category_id": self.category_id,
            "privacy": self.privacy,
            "made_for_kids": self.made_for_kids,
            "notify_subscribers": self.notify_subscribers,
            "language": self.language,
            "audio_language": self.audio_language,
            "publish_at": self.publish_at,
            "synthetic_media": self.synthetic_media,
            "paid_promotion": self.paid_promotion,
            "playlist_id": self.playlist_id,
            "wait_processed_secs": self.wait_processed_secs,
            "thumbnail": self.thumbnail.as_ref().map(|p| p.display().to_string()),
        })
    }
}

struct PreparedThumbnail {
    bytes: Vec<u8>,
    mime: &'static str,
    compressed: bool,
}

fn thumbnail_report(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).map_err(|e| {
        YtError::new("io_error", format!("cannot read thumbnail {}: {e}", path.display()))
    })?;
    if bytes.is_empty() {
        return err(format!("thumbnail {} is empty", path.display()));
    }
    match image_dimensions(&bytes) {
        Some((width, height, format)) => Ok(json!({
            "path": path.display().to_string(),
            "size_bytes": bytes.len(),
            "width": width,
            "height": height,
            "format": format,
            "over_2mb": bytes.len() > 2 * 1024 * 1024,
        })),
        None => err("thumbnail must be a JPEG or PNG image"),
    }
}

/// Read a thumbnail, compressing it under 2 MB when needed.
/// Compression shells out to python3+Pillow first, then ffmpeg;
/// no image dependency is bundled in the binary.
fn prepare_thumbnail(path: &Path) -> Result<PreparedThumbnail> {
    let report = thumbnail_report(path)?;
    let bytes = fs::read(path)?;
    if bytes.len() <= 2 * 1024 * 1024 {
        return Ok(PreparedThumbnail {
            mime: if report["format"] == "png" {
                "image/png"
            } else {
                "image/jpeg"
            },
            bytes,
            compressed: false,
        });
    }
    match compress_thumbnail(path) {
        Ok(compressed) if compressed.len() <= 2 * 1024 * 1024 => Ok(PreparedThumbnail {
            bytes: compressed,
            mime: "image/jpeg",
            compressed: true,
        }),
        Ok(_) => Err(YtError::new(
            "invalid_argument",
            "thumbnail is larger than 2 MB and automatic compression could not get it under the limit",
        )
        .with_hint("Resize it to at most 1280x720 JPEG under 2 MB and retry.")),
        Err(reason) => Err(YtError::new(
            "invalid_argument",
            format!(
                "thumbnail is larger than 2 MB (YouTube limit) and automatic compression failed: {reason}"
            ),
        )
        .with_hint(
            "Install python3 with Pillow or ffmpeg for automatic compression, or resize it to at most 1280x720 JPEG under 2 MB.",
        )),
    }
}

fn compress_thumbnail(path: &Path) -> std::result::Result<Vec<u8>, String> {
    let tmp = std::env::temp_dir().join(format!(
        "youtube-cli-thumb-{}.jpg",
        random_token(8).unwrap_or_else(|_| "tmp".to_string())
    ));
    let pillow = std::process::Command::new("python3")
        .args([
            "-c",
            "import sys\nfrom PIL import Image\nim = Image.open(sys.argv[1]).convert('RGB')\nim.thumbnail((1280, 720))\nfor q in (90, 82, 74, 66, 58, 50, 42):\n    im.save(sys.argv[2], 'JPEG', quality=q, optimize=True)\n    import os\n    if os.path.getsize(sys.argv[2]) <= 2 * 1024 * 1024:\n        break\n",
        ])
        .arg(path)
        .arg(&tmp)
        .output();
    let last_error: String;
    match pillow {
        Ok(out) if out.status.success() => {
            let bytes = fs::read(&tmp).map_err(|e| e.to_string())?;
            let _ = fs::remove_file(&tmp);
            return Ok(bytes);
        }
        Ok(out) => {
            last_error = String::from_utf8_lossy(&out.stderr)
                .lines()
                .last()
                .unwrap_or("python3/Pillow failed")
                .to_string();
        }
        Err(e) => last_error = format!("python3 not available: {e}"),
    }
    let ffmpeg = std::process::Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(path)
        .args([
            "-vf",
            "scale='min(1280,iw)':'min(720,ih)':force_original_aspect_ratio=decrease",
            "-q:v",
            "4",
        ])
        .arg(&tmp)
        .output();
    match ffmpeg {
        Ok(out) if out.status.success() => {
            let bytes = fs::read(&tmp).map_err(|e| e.to_string())?;
            let _ = fs::remove_file(&tmp);
            Ok(bytes)
        }
        Ok(out) => Err(format!(
            "{last_error}; ffmpeg: {}",
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .last()
                .unwrap_or("failed")
        )),
        Err(e) => Err(format!("{last_error}; ffmpeg not available: {e}")),
    }
}

/// ffprobe media info when available; Err(reason) is a warning,
/// never a hard failure (ffprobe is broken on some hosts).
fn probe_media(path: &Path) -> std::result::Result<Value, String> {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .map_err(|e| format!("ffprobe not available: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr.lines().next().unwrap_or("ffprobe failed");
        return Err(format!("ffprobe could not probe the file: {first}"));
    }
    let v: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "ffprobe returned invalid JSON".to_string())?;
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let video = streams.iter().find(|s| s["codec_type"] == "video");
    let audio = streams.iter().find(|s| s["codec_type"] == "audio");
    Ok(json!({
        "duration_secs": v["format"]["duration"].as_str()
            .and_then(|d| d.parse::<f64>().ok()),
        "format": v["format"]["format_name"].as_str(),
        "width": video.and_then(|s| s["width"].as_u64()),
        "height": video.and_then(|s| s["height"].as_u64()),
        "video_codec": video.and_then(|s| s["codec_name"].as_str()),
        "audio_codec": audio.and_then(|s| s["codec_name"].as_str()),
        "audio_channels": audio.and_then(|s| s["channels"].as_u64()),
    }))
}

enum RawBody {
    None,
    Json(Value),
    Form(Vec<(String, String)>),
    Bytes(Vec<u8>),
}

pub struct YouTube {
    config_dir: PathBuf,
    profile: String,
    agent: ureq::Agent,
}

impl YouTube {
    pub fn new(config_dir: PathBuf, profile: &str) -> Result<Self> {
        validate_profile(profile)?;
        install_crypto_provider();
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(600)))
            .user_agent(concat!("youtube-cli/", env!("CARGO_PKG_VERSION")))
            .build();
        Ok(Self {
            config_dir,
            profile: profile.to_string(),
            agent: config.into(),
        })
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    fn client_secret_path(&self) -> PathBuf {
        self.config_dir.join("client_secret.json")
    }

    fn profile_dir(&self) -> PathBuf {
        self.config_dir.join("profiles").join(&self.profile)
    }

    fn token_path(&self) -> PathBuf {
        self.profile_dir().join("token.json")
    }

    fn pending_path(&self) -> PathBuf {
        self.profile_dir().join("pending_auth.json")
    }

    fn client_credentials(&self) -> Result<(String, String, Option<String>)> {
        let path = self.client_secret_path();
        if !path.exists() {
            return err(format!(
                "client_secret.json not found at {}. Download the OAuth desktop client JSON from Google Cloud Console and run: youtube-cli auth import <file>",
                path.display()
            ));
        }
        let v = read_json(&path)?;
        let inner = if v.get("installed").is_some() {
            &v["installed"]
        } else if v.get("web").is_some() {
            &v["web"]
        } else {
            &v
        };
        let id = inner["client_id"].as_str().unwrap_or("");
        let secret = inner["client_secret"].as_str().unwrap_or("");
        if id.is_empty() || secret.is_empty() {
            return err(format!(
                "{} does not look like an OAuth client JSON (missing client_id/client_secret)",
                path.display()
            ));
        }
        Ok((
            id.to_string(),
            secret.to_string(),
            inner["project_id"].as_str().map(|s| s.to_string()),
        ))
    }

    pub fn import_client_secret(&self, source: &Path, force: bool) -> Result<Value> {
        let dest = self.client_secret_path();
        if dest.exists() && !force {
            return err(format!(
                "{} already exists; pass --force to replace it",
                dest.display()
            ));
        }
        let bytes = fs::read(source)
            .map_err(|e| YtError::new("io_error", format!("cannot read {}: {e}", source.display())))?;
        let v: Value = serde_json::from_slice(&bytes)
            .map_err(|e| YtError::new("invalid_config", format!("{} is not valid JSON: {e}", source.display())))?;
        let inner = if v.get("installed").is_some() {
            &v["installed"]
        } else if v.get("web").is_some() {
            &v["web"]
        } else {
            &v
        };
        if inner["client_id"].as_str().unwrap_or("").is_empty()
            || inner["client_secret"].as_str().unwrap_or("").is_empty()
        {
            return err("that JSON has no client_id/client_secret; download the OAuth desktop client JSON from Google Cloud Console");
        }
        write_private(&dest, &bytes)?;
        Ok(json!({
            "imported": true,
            "path": dest.display().to_string(),
            "project_id": inner["project_id"].as_str(),
            "next": "youtube-cli auth login   (desktop)   or   youtube-cli auth url   (server/headless)",
        }))
    }

    pub fn auth_status(&self) -> Value {
        let project_id = self
            .client_credentials()
            .ok()
            .and_then(|(_, _, p)| p);
        let token = read_json(&self.token_path()).ok();
        let authorized = token
            .as_ref()
            .map(|t| !t["refresh_token"].as_str().unwrap_or("").is_empty())
            .unwrap_or(false);
        json!({
            "profile": self.profile,
            "config_dir": self.config_dir.display().to_string(),
            "client_secret_configured": self.client_secret_path().exists(),
            "project_id": project_id,
            "authorized": authorized,
            "access_token_expires_at": token.as_ref().and_then(|t| t["expires_at"].as_u64()),
            "scope": SCOPES,
            "granted_scope": token.as_ref().and_then(|t| t["scope"].as_str()),
            "analytics_authorized": token.as_ref()
                .and_then(|t| t["scope"].as_str())
                .map(|s| s.split_whitespace().any(|x| x == ANALYTICS_SCOPE))
                .unwrap_or(false),
        })
    }

    /// Start OAuth: saves PKCE verifier + state, returns the consent URL.
    pub fn begin_auth(&self, redirect_uri: Option<&str>) -> Result<Value> {
        self.begin_auth_scoped(redirect_uri, false)
    }

    /// Like `begin_auth`, optionally also requesting the monetary
    /// analytics scope (revenue metrics; needs a monetized channel).
    pub fn begin_auth_scoped(
        &self,
        redirect_uri: Option<&str>,
        include_monetary: bool,
    ) -> Result<Value> {
        let scope = if include_monetary {
            format!("{SCOPES} {ANALYTICS_MONETARY_SCOPE}")
        } else {
            SCOPES.to_string()
        };
        let (client_id, _, _) = self.client_credentials()?;
        let redirect_uri = redirect_uri.unwrap_or(DEFAULT_REDIRECT_URI).to_string();
        let verifier = random_token(32)?;
        let challenge = base64url(&Sha256::digest(verifier.as_bytes()));
        let state = random_token(16)?;
        write_json_private(
            &self.pending_path(),
            &json!({
                "state": state,
                "code_verifier": verifier,
                "redirect_uri": redirect_uri,
                "created_at": now_secs(),
            }),
        )?;
        let params: Vec<(&str, &str)> = vec![
            ("client_id", &client_id),
            ("redirect_uri", &redirect_uri),
            ("response_type", "code"),
            ("scope", scope.as_str()),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ];
        let query = params
            .iter()
            .map(|(k, v)| format!("{}={}", k, percent_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        Ok(json!({
            "url": format!("{AUTH_URL}?{query}"),
            "redirect_uri": redirect_uri,
            "profile": self.profile,
            "instructions": "Open the URL, choose the channel account and accept. On a desktop use `auth login` instead; on a server, copy the full redirect URL from the browser address bar (the page itself will not load) and run: youtube-cli auth complete '<redirect-url>'",
        }))
    }

    /// Finish OAuth with a bare code or the full redirect URL.
    pub fn complete_auth(&self, input: &str) -> Result<Value> {
        let (code, state) = parse_auth_input(input)?;
        let pending = read_json(&self.pending_path()).map_err(|_| {
            "no pending authorization; run `youtube-cli auth url` (or `auth login`) first"
                .to_string()
        })?;
        if let Some(state) = &state {
            if state != pending["state"].as_str().unwrap_or("") {
                return err("state mismatch: that redirect URL does not belong to the pending authorization; start again with `auth url`");
            }
        }
        let (client_id, client_secret, _) = self.client_credentials()?;
        let redirect_uri = pending["redirect_uri"]
            .as_str()
            .unwrap_or(DEFAULT_REDIRECT_URI)
            .to_string();
        let verifier = pending["code_verifier"].as_str().unwrap_or("").to_string();
        let (status, _, body) = self.raw(
            "POST",
            TOKEN_URL,
            &[],
            RawBody::Form(vec![
                ("code".into(), code),
                ("client_id".into(), client_id),
                ("client_secret".into(), client_secret),
                ("redirect_uri".into(), redirect_uri),
                ("grant_type".into(), "authorization_code".into()),
                ("code_verifier".into(), verifier),
            ]),
        )?;
        if status != 200 {
            return Err(api_error(status, &body));
        }
        let token: Value = serde_json::from_str(&body)?;
        let refresh = token["refresh_token"].as_str().unwrap_or("");
        if refresh.is_empty() {
            return err("Google did not return a refresh_token. Revoke the app at https://myaccount.google.com/permissions and authorize again.");
        }
        self.save_token(&token, Some(refresh))?;
        let _ = fs::remove_file(self.pending_path());
        let mut out = json!({
            "authorized": true,
            "profile": self.profile,
        });
        match self.channel() {
            Ok(ch) => {
                out["channel"] = json!({
                    "id": ch["id"].as_str(),
                    "title": ch["snippet"]["title"].as_str(),
                });
            }
            Err(e) => {
                out["warning"] = json!(format!("authorized, but reading the channel failed: {e}"));
            }
        }
        Ok(out)
    }

    fn save_token(&self, token: &Value, refresh: Option<&str>) -> Result<()> {
        let expires_in = token["expires_in"].as_u64().unwrap_or(3600);
        let mut stored = json!({
            "access_token": token["access_token"].as_str().unwrap_or(""),
            "expires_at": now_secs() + expires_in,
            "scope": token["scope"].as_str().unwrap_or(SCOPES),
            "token_type": token["token_type"].as_str().unwrap_or("Bearer"),
        });
        let refresh = refresh
            .map(|s| s.to_string())
            .or_else(|| token["refresh_token"].as_str().map(|s| s.to_string()));
        if let Some(r) = refresh {
            stored["refresh_token"] = json!(r);
        }
        write_json_private(&self.token_path(), &stored)
    }

    fn access_token(&self) -> Result<String> {
        let token = read_json(&self.token_path()).map_err(|_| {
            YtError::new(
                "not_authorized",
                format!("profile '{}' is not authorized yet", self.profile),
            )
            .with_hint("Run `youtube-cli auth login`, or `auth url` + `auth complete` on a server.")
        })?;
        let access = token["access_token"].as_str().unwrap_or("");
        let expires_at = token["expires_at"].as_u64().unwrap_or(0);
        if !access.is_empty() && expires_at > now_secs() + 60 {
            return Ok(access.to_string());
        }
        let refresh = token["refresh_token"].as_str().unwrap_or("");
        if refresh.is_empty() {
            return err_code("auth_expired", "stored token has no refresh_token; authorize again");
        }
        let (client_id, client_secret, _) = self.client_credentials()?;
        let (status, _, body) = self.raw(
            "POST",
            TOKEN_URL,
            &[],
            RawBody::Form(vec![
                ("client_id".into(), client_id),
                ("client_secret".into(), client_secret),
                ("refresh_token".into(), refresh.to_string()),
                ("grant_type".into(), "refresh_token".into()),
            ]),
        )?;
        if status != 200 {
            if body.contains("invalid_grant") {
                return Err(YtError::new("auth_expired", "the stored authorization expired or was revoked (invalid_grant)")
                    .with_hint("Authorize again. If the OAuth consent screen is in Testing mode, refresh tokens expire after 7 days: publish the consent screen to production (Google Auth Platform > Audience > Publish app) and re-authorize once."));
            }
            return Err(api_error(status, &body));
        }
        let fresh: Value = serde_json::from_str(&body)?;
        self.save_token(&fresh, Some(refresh))?;
        Ok(fresh["access_token"].as_str().unwrap_or("").to_string())
    }

    pub fn logout(&self) -> Result<Value> {
        let had_token = self.token_path().exists();
        let _ = fs::remove_file(self.token_path());
        let _ = fs::remove_file(self.pending_path());
        Ok(json!({
            "logged_out": true,
            "profile": self.profile,
            "had_token": had_token,
        }))
    }

    fn raw(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: RawBody,
    ) -> Result<(u16, Vec<(String, String)>, String)> {
        macro_rules! apply {
            ($req:expr) => {{
                let mut req = $req;
                for (k, v) in headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req
            }};
        }
        let response = match (method, body) {
            ("GET", _) => apply!(self.agent.get(url)).call(),
            ("DELETE", _) => apply!(self.agent.delete(url)).call(),
            ("POST", RawBody::Json(v)) => apply!(self.agent.post(url)).send_json(&v),
            ("POST", RawBody::Form(f)) => apply!(self.agent.post(url)).send_form(f),
            ("POST", RawBody::Bytes(b)) => apply!(self.agent.post(url)).send(b),
            ("POST", RawBody::None) => apply!(self.agent.post(url)).send_empty(),
            ("PUT", RawBody::Json(v)) => apply!(self.agent.put(url)).send_json(&v),
            ("PUT", RawBody::Bytes(b)) => apply!(self.agent.put(url)).send(b),
            ("PUT", RawBody::None) => apply!(self.agent.put(url)).send_empty(),
            _ => return err(format!("unsupported request: {method}")),
        }
        .map_err(|e| YtError::new("network_error", format!("network error: {e}")).retryable())?;
        let status = response.status().as_u16();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_ascii_lowercase(),
                    v.to_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        let mut response = response;
        let text = response
            .body_mut()
            .read_to_string()
            .unwrap_or_default();
        Ok((status, headers, text))
    }

    fn api(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value> {
        let token = self.access_token()?;
        let mut url = format!("{API_BASE}{path}");
        if !query.is_empty() {
            let qs = query
                .iter()
                .map(|(k, v)| format!("{}={}", k, percent_encode(v)))
                .collect::<Vec<_>>()
                .join("&");
            url.push('?');
            url.push_str(&qs);
        }
        let headers = vec![
            ("Authorization".to_string(), format!("Bearer {token}")),
            ("Content-Type".to_string(), "application/json".to_string()),
        ];
        let raw_body = match body {
            Some(v) => RawBody::Json(v),
            None => RawBody::None,
        };
        let (status, _, text) = self.raw(method, &url, &headers, raw_body)?;
        let (bucket, units, operation) = quota_cost(method, path);
        self.record_quota(bucket, units, operation);
        if !(200..300).contains(&status) {
            return Err(api_error(status, &text));
        }
        if text.trim().is_empty() {
            return Ok(json!({ "ok": true, "status": status }));
        }
        Ok(serde_json::from_str(&text)?)
    }

    pub fn channel(&self) -> Result<Value> {
        let v = self.api(
            "GET",
            "/channels",
            &[
                ("part", "snippet,statistics,contentDetails".into()),
                ("mine", "true".into()),
            ],
            None,
        )?;
        match v["items"].get(0) {
            Some(item) => Ok(item.clone()),
            None => err_code("not_found", "the authorized account has no YouTube channel"),
        }
    }


    pub fn videos_list(&self, opts: &VideosListOptions) -> Result<Value> {
        if let Some(p) = &opts.privacy {
            if !matches!(p.as_str(), "public" | "unlisted" | "private") {
                return err("privacy filter must be public, unlisted or private");
            }
        }
        if !matches!(opts.order.as_str(), "date" | "relevance" | "title" | "viewCount") {
            return err("order must be date, relevance, title or viewCount");
        }
        let channel = self.channel()?;
        let limit = opts.limit.clamp(1, 50);
        // Candidate ids: search inside the channel when a query is
        // given (search bucket), else the uploads playlist (1 unit).
        let (ids, next_page_token, total_results, source) = if let Some(query) = &opts.query {
            if query.trim().is_empty() {
                return err("query must not be empty");
            }
            let mut params: Vec<(&str, String)> = vec![
                ("part", "snippet".into()),
                ("type", "video".into()),
                ("forMine", "true".into()),
                ("q", query.clone()),
                ("order", opts.order.clone()),
                ("maxResults", limit.to_string()),
            ];
            if let Some(t) = &opts.page_token {
                params.push(("pageToken", t.clone()));
            }
            let v = self.api("GET", "/search", &params, None)?;
            let ids: Vec<String> = v["items"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|i| i["id"]["videoId"].as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            (
                ids,
                v["nextPageToken"].as_str().map(|s| s.to_string()),
                v["pageInfo"]["totalResults"].as_u64(),
                "search",
            )
        } else {
            let uploads = channel["contentDetails"]["relatedPlaylists"]["uploads"]
                .as_str()
                .unwrap_or("");
            if uploads.is_empty() {
                return err_code("not_found", "channel has no uploads playlist");
            }
            let mut query: Vec<(&str, String)> = vec![
                ("part", "contentDetails".into()),
                ("playlistId", uploads.into()),
                ("maxResults", limit.to_string()),
            ];
            if let Some(t) = &opts.page_token {
                query.push(("pageToken", t.clone()));
            }
            let v = self.api("GET", "/playlistItems", &query, None)?;
            let ids: Vec<String> = v["items"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|i| {
                            i["contentDetails"]["videoId"]
                                .as_str()
                                .map(|s| s.to_string())
                        })
                        .collect()
                })
                .unwrap_or_default();
            (
                ids,
                v["nextPageToken"].as_str().map(|s| s.to_string()),
                v["pageInfo"]["totalResults"].as_u64(),
                "uploads_playlist",
            )
        };
        // One batch videos.list enriches privacy/duration/views and
        // lets the privacy filter and title/view ordering work.
        let mut videos: Vec<Value> = Vec::new();
        if !ids.is_empty() {
            let details = self.videos_get(&ids)?;
            let items: Vec<Value> = if ids.len() == 1 {
                vec![details]
            } else {
                details["videos"].as_array().cloned().unwrap_or_default()
            };
            for item in items {
                let privacy = item["status"]["privacyStatus"].as_str().unwrap_or("");
                if let Some(filter) = &opts.privacy {
                    if privacy != filter {
                        continue;
                    }
                }
                let id = item["id"].as_str().unwrap_or("").to_string();
                videos.push(json!({
                    "id": id,
                    "title": item["snippet"]["title"].as_str(),
                    "description": item["snippet"]["description"].as_str(),
                    "published_at": item["snippet"]["publishedAt"].as_str(),
                    "privacy_status": privacy,
                    "publish_at": item["status"]["publishAt"].as_str(),
                    "duration": item["contentDetails"]["duration"].as_str(),
                    "view_count": item["statistics"]["viewCount"].as_str()
                        .and_then(|v| v.parse::<u64>().ok()),
                    "language": item["snippet"]["defaultLanguage"].as_str(),
                    "audio_language": item["snippet"]["defaultAudioLanguage"].as_str(),
                    "url": format!("https://www.youtube.com/watch?v={id}"),
                }));
            }
        }
        match opts.order.as_str() {
            "title" => videos.sort_by(|a, b| {
                a["title"]
                    .as_str()
                    .unwrap_or("")
                    .to_lowercase()
                    .cmp(&b["title"].as_str().unwrap_or("").to_lowercase())
            }),
            "viewCount" => videos.sort_by(|a, b| {
                b["view_count"]
                    .as_u64()
                    .unwrap_or(0)
                    .cmp(&a["view_count"].as_u64().unwrap_or(0))
            }),
            "date" if opts.query.is_none() => {}
            _ => {}
        }
        Ok(json!({
            "channel_id": channel["id"].as_str(),
            "channel_title": channel["snippet"]["title"].as_str(),
            "source": source,
            "query": opts.query,
            "privacy_filter": opts.privacy,
            "order": opts.order,
            "videos": videos,
            "next_page_token": next_page_token,
            "total_results": total_results,
        }))
    }

    pub fn video_get(&self, id: &str) -> Result<Value> {
        self.videos_get(&[id.to_string()])
    }


    /// Resolve upload options against profile defaults.
    fn resolve_upload(&self, opts: &UploadOptions) -> Result<EffectiveUpload> {
        let defaults = self.defaults();
        let language = opts.language.clone().or(defaults.language.clone());
        let audio_language = opts
            .audio_language
            .clone()
            .or(defaults.audio_language.clone())
            .or_else(|| language.clone());
        let eff = EffectiveUpload {
            title: opts.title.clone(),
            description: opts.description.clone(),
            tags: opts.tags.clone(),
            category_id: opts
                .category_id
                .clone()
                .or(defaults.category_id.clone())
                .unwrap_or_else(|| "22".to_string()),
            privacy: opts
                .privacy
                .clone()
                .or(defaults.privacy.clone())
                .unwrap_or_else(|| "private".to_string()),
            made_for_kids: opts.made_for_kids.or(defaults.made_for_kids).unwrap_or(false),
            notify_subscribers: opts
                .notify_subscribers
                .or(defaults.notify_subscribers)
                .unwrap_or(false),
            thumbnail: opts.thumbnail.clone(),
            language,
            audio_language,
            publish_at: opts.publish_at.clone(),
            synthetic_media: opts.synthetic_media,
            paid_promotion: opts.paid_promotion,
            playlist_id: opts.playlist_id.clone(),
            wait_processed_secs: opts.wait_processed_secs,
        };
        Self::validate_effective(&eff)?;
        Ok(eff)
    }

    fn validate_effective(eff: &EffectiveUpload) -> Result<()> {
        let problems = Self::upload_problems(eff);
        if problems.is_empty() {
            Ok(())
        } else {
            err(problems.join("; "))
        }
    }

    /// All metadata problems at once, for dry-run reporting.
    fn upload_problems(eff: &EffectiveUpload) -> Vec<String> {
        let mut problems = Vec::new();
        if eff.title.trim().is_empty() {
            problems.push("title is required".to_string());
        }
        if eff.title.chars().count() > 100 {
            problems.push(format!(
                "title is {} characters, max 100",
                eff.title.chars().count()
            ));
        }
        if eff.title.contains('<') || eff.title.contains('>') {
            problems.push("title must not contain < or >".to_string());
        }
        if eff.description.chars().count() > 5000 {
            problems.push(format!(
                "description is {} characters, max 5000",
                eff.description.chars().count()
            ));
        }
        let tags_chars = tags_total_chars(&eff.tags);
        if tags_chars > 500 {
            problems.push(format!(
                "tags total {tags_chars} characters, max 500 including commas"
            ));
        }
        if !matches!(eff.privacy.as_str(), "public" | "unlisted" | "private") {
            problems.push("privacy must be public, unlisted or private".to_string());
        }
        if eff.category_id.is_empty()
            || !eff.category_id.chars().all(|c| c.is_ascii_digit())
        {
            problems.push(
                "category must be a numeric YouTube category id (25 = News & Politics)"
                    .to_string(),
            );
        }
        if let Some(l) = &eff.language {
            if let Err(e) = validate_language(l) {
                problems.push(e.message);
            }
        }
        if let Some(l) = &eff.audio_language {
            if let Err(e) = validate_language(l) {
                problems.push(e.message);
            }
        }
        if let Some(publish_at) = &eff.publish_at {
            if let Err(e) = validate_publish_at(publish_at) {
                problems.push(e.message);
            }
            if eff.privacy != "private" {
                problems.push(
                    "publish_at requires privacy private until the scheduled moment"
                        .to_string(),
                );
            }
        }
        problems
    }

    fn quota_estimate(eff: &EffectiveUpload) -> Value {
        let mut units = 0u64;
        if eff.thumbnail.is_some() {
            units += 50;
        }
        if eff.playlist_id.is_some() {
            units += 50;
        }
        json!({
            "uploads_bucket": 1,
            "search_bucket": 0,
            "units_estimate": units,
            "note": "videos.insert uses the uploads bucket (100/day); thumbnail and playlist insert cost 50 units each; wait_processed polls cost 1 unit each.",
        })
    }

    /// Full dry-run: validates metadata, file, thumbnail and media
    /// probe, warns about a possible duplicate title, and reports
    /// every check. Nothing is uploaded and no upload quota is spent
    /// (the duplicate check reads the recent uploads playlist).
    pub fn validate_upload(&self, path: &Path, opts: &UploadOptions) -> Result<Value> {
        let defaults = self.defaults();
        // Resolve without failing fast so all problems are reported.
        let eff = EffectiveUpload {
            title: opts.title.clone(),
            description: opts.description.clone(),
            tags: opts.tags.clone(),
            category_id: opts
                .category_id
                .clone()
                .or(defaults.category_id.clone())
                .unwrap_or_else(|| "22".to_string()),
            privacy: opts
                .privacy
                .clone()
                .or(defaults.privacy.clone())
                .unwrap_or_else(|| "private".to_string()),
            made_for_kids: opts.made_for_kids.or(defaults.made_for_kids).unwrap_or(false),
            notify_subscribers: opts
                .notify_subscribers
                .or(defaults.notify_subscribers)
                .unwrap_or(false),
            thumbnail: opts.thumbnail.clone(),
            language: opts.language.clone().or(defaults.language.clone()),
            audio_language: opts
                .audio_language
                .clone()
                .or(defaults.audio_language.clone())
                .or_else(|| opts.language.clone().or(defaults.language.clone())),
            publish_at: opts.publish_at.clone(),
            synthetic_media: opts.synthetic_media,
            paid_promotion: opts.paid_promotion,
            playlist_id: opts.playlist_id.clone(),
            wait_processed_secs: opts.wait_processed_secs,
        };
        let mut checks: Vec<Value> = Vec::new();
        let mut check = |name: &str, status: &str, detail: String| {
            checks.push(json!({ "name": name, "status": status, "detail": detail }));
        };
        let metadata_problems = Self::upload_problems(&eff);
        let metadata_ok = metadata_problems.is_empty();
        for problem in metadata_problems {
            check("metadata", "error", problem);
        }
        if metadata_ok {
            check(
                "metadata",
                "ok",
                format!(
                    "title {} chars, description {} chars, tags {} chars",
                    eff.title.chars().count(),
                    eff.description.chars().count(),
                    tags_total_chars(&eff.tags)
                ),
            );
        }
        if eff.description.contains('<') || eff.description.contains('>') {
            check(
                "description",
                "warning",
                "description contains < or >; YouTube strips angle brackets".into(),
            );
        }
        let meta = fs::metadata(path).ok();
        let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        match &meta {
            Some(m) if m.is_file() && m.len() > 0 => check(
                "file",
                "ok",
                format!("{} bytes, {}", m.len(), mime_from_extension(path)),
            ),
            _ => check(
                "file",
                "error",
                format!("{} is not a non-empty file", path.display()),
            ),
        }
        if mime_from_extension(path) == "application/octet-stream" {
            check(
                "file_type",
                "warning",
                "unknown video extension; YouTube may reject the format".into(),
            );
        }
        let probe = probe_media(path);
        match &probe {
            Ok(info) => {
                check(
                    "media_probe",
                    "ok",
                    format!(
                        "{}x{}, duration {}s, video {}, audio {}",
                        info["width"].as_u64().unwrap_or(0),
                        info["height"].as_u64().unwrap_or(0),
                        info["duration_secs"].as_f64().unwrap_or(0.0),
                        info["video_codec"].as_str().unwrap_or("none"),
                        info["audio_codec"].as_str().unwrap_or("none"),
                    ),
                );
                if info["audio_codec"].is_null() {
                    check("audio", "warning", "no audio stream detected".into());
                }
            }
            Err(reason) => check("media_probe", "warning", reason.clone()),
        }
        let mut thumbnail_info = Value::Null;
        if let Some(thumbnail) = &eff.thumbnail {
            match thumbnail_report(thumbnail) {
                Ok(info) => {
                    let over = info["size_bytes"].as_u64().unwrap_or(0) > 2 * 1024 * 1024;
                    check(
                        "thumbnail",
                        if over { "warning" } else { "ok" },
                        format!(
                            "{}x{} {}, {} bytes{}",
                            info["width"].as_u64().unwrap_or(0),
                            info["height"].as_u64().unwrap_or(0),
                            info["format"].as_str().unwrap_or(""),
                            info["size_bytes"].as_u64().unwrap_or(0),
                            if over {
                                "; over 2 MB, will be compressed automatically"
                            } else {
                                ""
                            },
                        ),
                    );
                    thumbnail_info = info;
                }
                Err(e) => check("thumbnail", "error", e.message.clone()),
            }
        }
        let status = self.auth_status();
        let authorized = status["authorized"].as_bool().unwrap_or(false);
        check(
            "authorization",
            if authorized { "ok" } else { "warning" },
            if authorized {
                "profile is authorized".into()
            } else {
                "profile is not authorized yet; upload would fail".into()
            },
        );
        let mut duplicate = json!({ "checked": false, "matches": [] });
        if authorized && !eff.title.trim().is_empty() {
            match self.recent_titles() {
                Ok(recent) => {
                    let wanted = eff.title.trim().to_lowercase();
                    let matches: Vec<Value> = recent
                        .iter()
                        .filter(|v| {
                            v["title"].as_str().unwrap_or("").trim().to_lowercase() == wanted
                        })
                        .cloned()
                        .collect();
                    if matches.is_empty() {
                        check(
                            "duplicate_title",
                            "ok",
                            format!("no exact title match in the {} most recent uploads", recent.len()),
                        );
                    } else {
                        check(
                            "duplicate_title",
                            "warning",
                            format!(
                                "a video with this exact title already exists: {}",
                                matches[0]["url"].as_str().unwrap_or("")
                            ),
                        );
                    }
                    duplicate = json!({
                        "checked": true,
                        "checked_recent": recent.len(),
                        "matches": matches,
                    });
                }
                Err(e) => {
                    check(
                        "duplicate_title",
                        "warning",
                        format!("could not check duplicates: {}", e.message),
                    );
                }
            }
        }
        let errors: Vec<String> = checks
            .iter()
            .filter(|c| c["status"] == "error")
            .map(|c| c["detail"].as_str().unwrap_or("").to_string())
            .collect();
        let warnings: Vec<String> = checks
            .iter()
            .filter(|c| c["status"] == "warning")
            .map(|c| c["detail"].as_str().unwrap_or("").to_string())
            .collect();
        let report = json!({
            "dry_run": true,
            "valid": errors.is_empty(),
            "checks": checks,
            "warnings": warnings,
            "file": path.display().to_string(),
            "size_bytes": size_bytes,
            "content_type": mime_from_extension(path),
            "media": probe.unwrap_or(Value::Null),
            "thumbnail": thumbnail_info,
            "duplicate_title": duplicate,
            "effective": eff.to_json(),
            "quota_estimate": Self::quota_estimate(&eff),
            "client_secret_configured": status["client_secret_configured"].as_bool().unwrap_or(false),
            "authorized": authorized,
            "profile": self.profile,
        });
        if errors.is_empty() {
            Ok(report)
        } else {
            let mut error = YtError::new(
                "invalid_argument",
                format!("upload validation failed: {}", errors.join("; ")),
            );
            error.details = Some(report);
            Err(error)
        }
    }

    fn recent_titles(&self) -> Result<Vec<Value>> {
        let list = self.videos_list(&VideosListOptions {
            limit: 50,
            ..Default::default()
        })?;
        Ok(list["videos"].as_array().cloned().unwrap_or_default())
    }

    /// Resumable upload in 8 MiB chunks; `progress(sent, total)` per chunk.
    pub fn upload(
        &self,
        path: &Path,
        opts: &UploadOptions,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Value> {
        let eff = self.resolve_upload(opts)?;
        // Prepare (and if needed compress) the thumbnail before
        // spending upload quota.
        let prepared_thumbnail = match &eff.thumbnail {
            Some(thumbnail) => Some(prepare_thumbnail(thumbnail)?),
            None => None,
        };
        let mut file = fs::File::open(path)
            .map_err(|e| YtError::new("io_error", format!("cannot open {}: {e}", path.display())))?;
        let total = file.metadata()?.len();
        if total == 0 {
            return err(format!("{} is empty", path.display()));
        }
        let mime = mime_from_extension(path);
        let token = self.access_token()?;

        let mut url = format!(
            "{UPLOAD_BASE}/videos?uploadType=resumable&part=snippet,status"
        );
        url.push_str(&format!(
            "&notifySubscribers={}",
            if eff.notify_subscribers { "true" } else { "false" }
        ));
        let mut snippet = json!({
            "title": eff.title,
            "description": eff.description,
            "tags": eff.tags,
            "categoryId": eff.category_id,
        });
        if let Some(language) = &eff.language {
            snippet["defaultLanguage"] = json!(language);
        }
        if let Some(language) = &eff.audio_language {
            snippet["defaultAudioLanguage"] = json!(language);
        }
        let mut status_obj = json!({
            "privacyStatus": eff.privacy,
            "selfDeclaredMadeForKids": eff.made_for_kids,
        });
        if let Some(publish_at) = &eff.publish_at {
            status_obj["publishAt"] = json!(publish_at);
        }
        if let Some(synthetic) = eff.synthetic_media {
            status_obj["containsSyntheticMedia"] = json!(synthetic);
        }
        if let Some(paid) = eff.paid_promotion {
            status_obj["hasPaidProductPlacement"] = json!(paid);
        }
        let metadata = json!({ "snippet": snippet, "status": status_obj });
        let (status, headers, body) = self.raw(
            "POST",
            &url,
            &[
                ("Authorization".into(), format!("Bearer {token}")),
                ("Content-Type".into(), "application/json; charset=UTF-8".into()),
                ("X-Upload-Content-Length".into(), total.to_string()),
                ("X-Upload-Content-Type".into(), mime.into()),
            ],
            RawBody::Json(metadata),
        )?;
        if !(200..300).contains(&status) {
            return Err(api_error(status, &body));
        }
        self.record_quota(Some("uploads"), 0, "videos.insert");
        let session = headers
            .iter()
            .find(|(k, _)| k == "location")
            .map(|(_, v)| v.clone())
            .ok_or("upload session response had no Location header")?;

        let mut offset: u64 = 0;
        let mut failures: u32 = 0;
        loop {
            if offset >= total {
                match self.upload_status(&session, &token, total)? {
                    UploadState::Done(v) => {
                        return Ok(self.finish_upload(v, &eff, prepared_thumbnail.as_ref()))
                    }
                    UploadState::Resume(next) => offset = next,
                }
                continue;
            }
            let end = (offset + CHUNK_SIZE).min(total);
            let len = (end - offset) as usize;
            let mut buf = vec![0u8; len];
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut buf)?;
            let result = self.raw(
                "PUT",
                &session,
                &[
                    ("Authorization".into(), format!("Bearer {token}")),
                    ("Content-Type".into(), mime.into()),
                    (
                        "Content-Range".into(),
                        format!("bytes {}-{}/{total}", offset, end - 1),
                    ),
                ],
                RawBody::Bytes(buf),
            );
            match result {
                Ok((200, _, body)) | Ok((201, _, body)) => {
                    let v: Value = serde_json::from_str(&body)?;
                    progress(total, total);
                    return Ok(self.finish_upload(v, &eff, prepared_thumbnail.as_ref()));
                }
                Ok((308, headers, _)) => {
                    failures = 0;
                    offset = headers
                        .iter()
                        .find(|(k, _)| k == "range")
                        .and_then(|(_, v)| parse_range_next(v))
                        .unwrap_or(end);
                    progress(offset, total);
                }
                Ok((status, _, body)) if status == 429 || status >= 500 => {
                    failures += 1;
                    if failures > MAX_RETRIES {
                        return Err(api_error(status, &body));
                    }
                    backoff(failures);
                    if let UploadState::Resume(next) =
                        self.upload_status(&session, &token, total)?
                    {
                        offset = next;
                    }
                }
                Ok((status, _, body)) => return Err(api_error(status, &body)),
                Err(e) => {
                    failures += 1;
                    if failures > MAX_RETRIES {
                        return Err(e);
                    }
                    backoff(failures);
                    match self.upload_status(&session, &token, total) {
                        Ok(UploadState::Done(v)) => {
                            return Ok(self.finish_upload(v, &eff, prepared_thumbnail.as_ref()))
                        }
                        Ok(UploadState::Resume(next)) => offset = next,
                        Err(_) => {}
                    }
                }
            }
        }
    }

    fn upload_status(&self, session: &str, token: &str, total: u64) -> Result<UploadState> {
        let (status, headers, body) = self.raw(
            "PUT",
            session,
            &[
                ("Authorization".into(), format!("Bearer {token}")),
                ("Content-Range".into(), format!("bytes */{total}")),
            ],
            RawBody::None,
        )?;
        match status {
            200 | 201 => Ok(UploadState::Done(serde_json::from_str(&body)?)),
            308 => Ok(UploadState::Resume(
                headers
                    .iter()
                    .find(|(k, _)| k == "range")
                    .and_then(|(_, v)| parse_range_next(v))
                    .unwrap_or(0),
            )),
            404 => err_code("upload_session_expired", "upload session expired; start the upload again"),
            _ => Err(api_error(status, &body)),
        }
    }

    /// Set a custom thumbnail (thumbnails.set). JPEG/PNG; over 2 MB
    /// it is compressed automatically when a local tool can do it.
    pub fn set_thumbnail(&self, video_id: &str, path: &Path) -> Result<Value> {
        let prepared = prepare_thumbnail(path)?;
        self.set_thumbnail_bytes(video_id, &prepared)
    }

    fn set_thumbnail_bytes(
        &self,
        video_id: &str,
        prepared: &PreparedThumbnail,
    ) -> Result<Value> {
        let token = self.access_token()?;
        let url = format!(
            "{UPLOAD_BASE}/thumbnails/set?videoId={}&uploadType=media",
            percent_encode(video_id)
        );
        let (status, _, body) = self.raw(
            "POST",
            &url,
            &[
                ("Authorization".into(), format!("Bearer {token}")),
                ("Content-Type".into(), prepared.mime.into()),
            ],
            RawBody::Bytes(prepared.bytes.clone()),
        )?;
        self.record_quota(None, 50, "thumbnails.set");
        if !(200..300).contains(&status) {
            return Err(api_error(status, &body));
        }
        let v: Value = serde_json::from_str(&body)?;
        Ok(json!({
            "video_id": video_id,
            "thumbnail_set": true,
            "thumbnail_compressed": prepared.compressed,
            "thumbnails": v["items"][0].clone(),
        }))
    }

    fn finish_upload(
        &self,
        v: Value,
        eff: &EffectiveUpload,
        prepared_thumbnail: Option<&PreparedThumbnail>,
    ) -> Value {
        let mut result = upload_result(v);
        let id = result["id"].as_str().unwrap_or("").to_string();
        result["thumbnail_requested"] = json!(prepared_thumbnail.is_some());
        result["thumbnail_applied"] = json!(false);
        // Set the thumbnail only after processing finishes: setting it
        // while YouTube is still processing lets the auto-generated
        // frames overwrite the custom thumbnail (seen in production
        // with Shorts). A requested thumbnail therefore implies
        // waiting for processing, up to the wait timeout.
        let wait_secs = eff
            .wait_processed_secs
            .or_else(|| prepared_thumbnail.map(|_| 600));
        let mut processing_done = wait_secs.is_none();
        if let Some(timeout_secs) = wait_secs {
            let processing = self.wait_processed(&id, timeout_secs);
            if let Some(privacy) = processing["privacy_status"].as_str() {
                result["privacy_status"] = json!(privacy);
            }
            processing_done = !processing["timed_out"].as_bool().unwrap_or(true);
            result["processing"] = processing;
        }
        if let Some(prepared) = prepared_thumbnail {
            if processing_done {
                match self.set_thumbnail_bytes(&id, prepared) {
                    Ok(th) => {
                        result["thumbnail_applied"] = json!(true);
                        result["thumbnail_compressed"] = json!(prepared.compressed);
                        result["thumbnail"] = th["thumbnails"].clone();
                    }
                    Err(e) => result["thumbnail_error"] = e.to_json(),
                }
            } else {
                result["thumbnail_error"] = YtError::new(
                    "processing_timeout",
                    "video is still processing; thumbnail was not set yet",
                )
                .with_hint(
                    "Set it once processing finishes: youtube-cli videos thumbnail <video-id> <image>",
                )
                .to_json();
            }
        }
        if let Some(playlist_id) = &eff.playlist_id {
            match self.playlist_item_add(playlist_id, &id, None) {
                Ok(added) => {
                    result["playlist"] = json!({
                        "added": true,
                        "playlist_id": playlist_id,
                        "item_id": added["item_id"].clone(),
                    });
                }
                Err(e) => {
                    result["playlist"] = json!({
                        "added": false,
                        "playlist_id": playlist_id,
                    });
                    result["playlist_error"] = e.to_json();
                }
            }
        }
        result["publish_at"] = json!(eff.publish_at);
        result["language"] = json!(eff.language);
        result["audio_language"] = json!(eff.audio_language);
        result["quota_estimate"] = Self::quota_estimate(eff);
        result
    }

    fn wait_processed(&self, id: &str, timeout_secs: u64) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs);
        loop {
            match self.video_status(id) {
                Ok(status) => {
                    let upload_status = status["upload_status"].as_str().unwrap_or("");
                    let processing_status =
                        status["processing_status"].as_str().unwrap_or("");
                    let done = matches!(upload_status, "processed" | "failed" | "rejected")
                        || matches!(processing_status, "succeeded" | "failed" | "terminated");
                    if done {
                        let mut out = status;
                        out["timed_out"] = json!(false);
                        return out;
                    }
                    if std::time::Instant::now() >= deadline {
                        let mut out = status;
                        out["timed_out"] = json!(true);
                        return out;
                    }
                }
                Err(e) => {
                    if std::time::Instant::now() >= deadline {
                        return json!({ "timed_out": true, "error": e.to_json() });
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    }


    pub fn video_update(&self, id: &str, update: &VideoUpdate) -> Result<Value> {
        if let Some(language) = &update.language {
            validate_language(language)?;
        }
        if let Some(language) = &update.audio_language {
            validate_language(language)?;
        }
        if let Some(publish_at) = &update.publish_at {
            validate_publish_at(publish_at)?;
        }
        if let Some(tags) = &update.tags {
            if tags_total_chars(tags) > 500 {
                return err("tags total more than 500 characters including commas");
            }
        }
        if let Some(title) = &update.title {
            if title.trim().is_empty() || title.chars().count() > 100 {
                return err("title must be 1-100 characters");
            }
        }
        if let Some(description) = &update.description {
            if description.chars().count() > 5000 {
                return err("description is longer than 5000 characters");
            }
        }
        let current = self.video_get(id)?;
        let snippet = &current["snippet"];
        let status = &current["status"];
        let defaults = self.defaults();
        // Scheduling forces private until publishAt; an explicit
        // non-private privacy with publish_at is a contradiction.
        if update.publish_at.is_some() {
            if let Some(p) = &update.privacy {
                if p != "private" {
                    return err(
                        "publish_at requires privacy private until the scheduled moment",
                    );
                }
            }
        }
        let privacy = if update.publish_at.is_some() {
            "private".to_string()
        } else {
            update
                .privacy
                .clone()
                .unwrap_or_else(|| status["privacyStatus"].as_str().unwrap_or("private").into())
        };
        if !matches!(privacy.as_str(), "public" | "unlisted" | "private") {
            return err("privacy must be public, unlisted or private");
        }
        let mut new_snippet = json!({
            "title": update.title.clone()
                .unwrap_or_else(|| snippet["title"].as_str().unwrap_or("").into()),
            "description": update.description.clone()
                .unwrap_or_else(|| snippet["description"].as_str().unwrap_or("").into()),
            "tags": update.tags.clone().unwrap_or_else(|| {
                snippet["tags"].as_array()
                    .map(|a| a.iter().filter_map(|t| t.as_str().map(|s| s.to_string())).collect())
                    .unwrap_or_default()
            }),
            "categoryId": update.category_id.clone()
                .unwrap_or_else(|| snippet["categoryId"].as_str().unwrap_or("22").into()),
        });
        // Language: explicit value wins, then current value, then
        // the profile default (fixes Studio reverting to English
        // on videos that have no language set).
        let language = update
            .language
            .clone()
            .or_else(|| snippet["defaultLanguage"].as_str().map(|s| s.to_string()))
            .or(defaults.language.clone());
        if let Some(language) = language {
            new_snippet["defaultLanguage"] = json!(language);
        }
        let audio_language = update
            .audio_language
            .clone()
            .or_else(|| snippet["defaultAudioLanguage"].as_str().map(|s| s.to_string()))
            .or(defaults.audio_language.clone());
        if let Some(language) = audio_language {
            new_snippet["defaultAudioLanguage"] = json!(language);
        }
        let mut new_status = json!({
            "privacyStatus": privacy,
            "selfDeclaredMadeForKids": update.made_for_kids
                .unwrap_or_else(|| status["selfDeclaredMadeForKids"].as_bool().unwrap_or(false)),
        });
        if let Some(publish_at) = &update.publish_at {
            new_status["publishAt"] = json!(publish_at);
        }
        if let Some(synthetic) = update
            .synthetic_media
            .or_else(|| status["containsSyntheticMedia"].as_bool())
        {
            new_status["containsSyntheticMedia"] = json!(synthetic);
        }
        if let Some(paid) = update
            .paid_promotion
            .or_else(|| status["hasPaidProductPlacement"].as_bool())
        {
            new_status["hasPaidProductPlacement"] = json!(paid);
        }
        let body = json!({
            "id": id,
            "snippet": new_snippet,
            "status": new_status,
        });
        let v = self.api("PUT", "/videos", &[("part", "snippet,status".into())], Some(body))?;
        Ok(json!({
            "updated": true,
            "id": id,
            "url": format!("https://www.youtube.com/watch?v={id}"),
            "privacy_status": v["status"]["privacyStatus"].as_str(),
            "publish_at": v["status"]["publishAt"].as_str(),
            "language": v["snippet"]["defaultLanguage"].as_str(),
            "audio_language": v["snippet"]["defaultAudioLanguage"].as_str(),
            "video": v,
        }))
    }

    pub fn video_delete(&self, id: &str) -> Result<Value> {
        self.api("DELETE", "/videos", &[("id", id.into())], None)?;
        Ok(json!({ "deleted": true, "id": id }))
    }


    /// Comment threads for one video, or the whole-channel inbox
    /// when `video_id` is None (allThreadsRelatedToChannelId).
    pub fn comments_list(
        &self,
        video_id: Option<&str>,
        limit: u32,
        order: &str,
        page_token: Option<&str>,
        moderation_status: Option<&str>,
        search_terms: Option<&str>,
    ) -> Result<Value> {
        if !matches!(order, "time" | "relevance") {
            return err("order must be time or relevance");
        }
        if let Some(status) = moderation_status {
            if !matches!(status, "published" | "heldForReview" | "likelySpam") {
                return err(
                    "moderation_status must be published, heldForReview or likelySpam",
                );
            }
        }
        let mut query: Vec<(&str, String)> = vec![
            ("part", "snippet,replies".into()),
            ("maxResults", limit.clamp(1, 100).to_string()),
            ("order", order.into()),
            ("textFormat", "plainText".into()),
        ];
        let channel_id;
        match video_id {
            Some(id) => query.push(("videoId", id.into())),
            None => {
                let channel = self.channel()?;
                channel_id = channel["id"].as_str().unwrap_or("").to_string();
                query.push(("allThreadsRelatedToChannelId", channel_id.clone()));
                if let Some(status) = moderation_status {
                    query.push(("moderationStatus", status.into()));
                }
            }
        }
        if let Some(terms) = search_terms {
            if !terms.trim().is_empty() {
                query.push(("searchTerms", terms.into()));
            }
        }
        if let Some(t) = page_token {
            query.push(("pageToken", t.into()));
        }
        let v = self.api("GET", "/commentThreads", &query, None)?;
        let comments: Vec<Value> = v["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|i| {
                        let top = &i["snippet"]["topLevelComment"];
                        json!({
                            "id": top["id"].as_str(),
                            "video_id": i["snippet"]["videoId"].as_str(),
                            "author": top["snippet"]["authorDisplayName"].as_str(),
                            "author_channel_id": top["snippet"]["authorChannelId"]["value"].as_str(),
                            "text": top["snippet"]["textDisplay"].as_str(),
                            "like_count": top["snippet"]["likeCount"].as_u64(),
                            "published_at": top["snippet"]["publishedAt"].as_str(),
                            "updated_at": top["snippet"]["updatedAt"].as_str(),
                            "moderation_status": top["snippet"]["moderationStatus"].as_str(),
                            "can_reply": i["snippet"]["canReply"].as_bool(),
                            "is_public": i["snippet"]["isPublic"].as_bool(),
                            "reply_count": i["snippet"]["totalReplyCount"].as_u64(),
                            "replies": i["replies"]["comments"].as_array().map(|rs| {
                                rs.iter().map(|r| json!({
                                    "id": r["id"].as_str(),
                                    "author": r["snippet"]["authorDisplayName"].as_str(),
                                    "text": r["snippet"]["textDisplay"].as_str(),
                                    "like_count": r["snippet"]["likeCount"].as_u64(),
                                    "published_at": r["snippet"]["publishedAt"].as_str(),
                                })).collect::<Vec<_>>()
                            }).unwrap_or_default(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({
            "video_id": video_id,
            "inbox": video_id.is_none(),
            "moderation_status": moderation_status,
            "search_terms": search_terms,
            "comments": comments,
            "next_page_token": v["nextPageToken"].as_str(),
            "total_results": v["pageInfo"]["totalResults"].as_u64(),
        }))
    }

    pub fn comment_add(&self, video_id: &str, text: &str) -> Result<Value> {
        if text.trim().is_empty() {
            return err("comment text is required");
        }
        let body = json!({
            "snippet": {
                "videoId": video_id,
                "topLevelComment": { "snippet": { "textOriginal": text } },
            }
        });
        let v = self.api("POST", "/commentThreads", &[("part", "snippet".into())], Some(body))?;
        Ok(json!({
            "commented": true,
            "id": v["snippet"]["topLevelComment"]["id"].as_str(),
            "video_id": video_id,
        }))
    }

    pub fn comment_reply(&self, parent_id: &str, text: &str) -> Result<Value> {
        if text.trim().is_empty() {
            return err("reply text is required");
        }
        let body = json!({
            "snippet": { "parentId": parent_id, "textOriginal": text }
        });
        let v = self.api("POST", "/comments", &[("part", "snippet".into())], Some(body))?;
        Ok(json!({
            "replied": true,
            "id": v["id"].as_str(),
            "parent_id": parent_id,
        }))
    }

    pub fn comment_update(&self, id: &str, text: &str) -> Result<Value> {
        if text.trim().is_empty() {
            return err("comment text is required");
        }
        let body = json!({
            "id": id,
            "snippet": { "textOriginal": text }
        });
        let v = self.api("PUT", "/comments", &[("part", "snippet".into())], Some(body))?;
        Ok(json!({
            "edited": true,
            "id": v["id"].as_str(),
            "text": v["snippet"]["textOriginal"].as_str(),
        }))
    }

    pub fn comment_delete(&self, id: &str) -> Result<Value> {
        self.api("DELETE", "/comments", &[("id", id.into())], None)?;
        Ok(json!({ "deleted": true, "id": id }))
    }

    pub fn comment_moderate(&self, id: &str, status: &str, ban_author: bool) -> Result<Value> {
        if !matches!(status, "published" | "heldForReview" | "rejected") {
            return err("moderation status must be published, heldForReview or rejected");
        }
        self.api(
            "POST",
            "/comments/setModerationStatus",
            &[
                ("id", id.into()),
                ("moderationStatus", status.into()),
                ("banAuthor", ban_author.to_string()),
            ],
            None,
        )?;
        Ok(json!({
            "moderated": true,
            "id": id,
            "moderation_status": status,
            "ban_author": ban_author,
        }))
    }


    pub fn search(
        &self,
        query: &str,
        limit: u32,
        page_token: Option<&str>,
        channel_id: Option<&str>,
        mine: bool,
        order: &str,
    ) -> Result<Value> {
        if query.trim().is_empty() && !mine && channel_id.is_none() {
            return err("search query is required");
        }
        if mine && channel_id.is_some() {
            return err("use either mine or channel_id, not both");
        }
        if !matches!(order, "date" | "relevance" | "title" | "viewCount" | "rating") {
            return err("order must be date, relevance, title, viewCount or rating");
        }
        let mut params: Vec<(&str, String)> = vec![
            ("part", "snippet".into()),
            ("type", "video".into()),
            ("order", order.into()),
            ("maxResults", limit.clamp(1, 50).to_string()),
        ];
        if !query.trim().is_empty() {
            params.push(("q", query.into()));
        }
        if mine {
            params.push(("forMine", "true".into()));
        }
        if let Some(channel) = channel_id {
            params.push(("channelId", channel.into()));
        }
        if let Some(t) = page_token {
            params.push(("pageToken", t.into()));
        }
        let v = self.api("GET", "/search", &params, None)?;
        let results: Vec<Value> = v["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|i| {
                        let id = i["id"]["videoId"].as_str();
                        json!({
                            "id": id,
                            "title": i["snippet"]["title"].as_str(),
                            "description": i["snippet"]["description"].as_str(),
                            "channel_id": i["snippet"]["channelId"].as_str(),
                            "channel_title": i["snippet"]["channelTitle"].as_str(),
                            "published_at": i["snippet"]["publishedAt"].as_str(),
                            "url": id.map(|id| format!("https://www.youtube.com/watch?v={id}")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({
            "query": query,
            "channel_id": channel_id,
            "mine": mine,
            "order": order,
            "results": results,
            "next_page_token": v["nextPageToken"].as_str(),
            "total_results": v["pageInfo"]["totalResults"].as_u64(),
        }))
    }

}
impl YouTube {
    fn defaults_path(&self) -> PathBuf {
        self.profile_dir().join("defaults.json")
    }

    fn quota_path(&self) -> PathBuf {
        self.profile_dir().join("quota.json")
    }

    /// Profile defaults (empty when never configured).
    pub fn defaults(&self) -> ProfileDefaults {
        read_json(&self.defaults_path())
            .map(|v| ProfileDefaults::from_json(&v))
            .unwrap_or_default()
    }

    pub fn defaults_value(&self) -> Value {
        json!({
            "profile": self.profile,
            "defaults": self.defaults().to_json(),
            "path": self.defaults_path().display().to_string(),
        })
    }

    /// Merge and store profile defaults; `None` fields keep the
    /// stored value, `Some("")` clears a string field.
    pub fn set_defaults(&self, patch: &ProfileDefaults) -> Result<Value> {
        let mut current = self.defaults();
        let merge_str = |slot: &mut Option<String>, value: &Option<String>| {
            if let Some(v) = value {
                *slot = if v.is_empty() { None } else { Some(v.clone()) };
            }
        };
        merge_str(&mut current.language, &patch.language);
        merge_str(&mut current.audio_language, &patch.audio_language);
        merge_str(&mut current.category_id, &patch.category_id);
        merge_str(&mut current.privacy, &patch.privacy);
        if patch.made_for_kids.is_some() {
            current.made_for_kids = patch.made_for_kids;
        }
        if patch.notify_subscribers.is_some() {
            current.notify_subscribers = patch.notify_subscribers;
        }
        current.validate()?;
        write_json_private(&self.defaults_path(), &current.to_json())?;
        Ok(self.defaults_value())
    }

    fn quota_state(&self) -> Value {
        let today = pacific_date(now_secs());
        let stored = read_json(&self.quota_path()).unwrap_or_else(|_| json!({}));
        if stored["date"].as_str() == Some(today.as_str()) {
            stored
        } else {
            json!({
                "date": today,
                "uploads": 0,
                "searches": 0,
                "units": 0,
                "operations": {},
            })
        }
    }

    /// Record one API operation in the local quota counter. The API
    /// does not expose usage, so this is a local estimate per
    /// profile and Pacific day; it never blocks a call.
    pub fn record_quota(&self, bucket: Option<&str>, units: u64, operation: &str) {
        let mut state = self.quota_state();
        match bucket {
            Some("uploads") => {
                state["uploads"] = json!(state["uploads"].as_u64().unwrap_or(0) + 1)
            }
            Some("search") => {
                state["searches"] = json!(state["searches"].as_u64().unwrap_or(0) + 1)
            }
            _ => {}
        }
        state["units"] = json!(state["units"].as_u64().unwrap_or(0) + units);
        let count = state["operations"][operation].as_u64().unwrap_or(0) + 1;
        state["operations"][operation] = json!(count);
        let _ = write_json_private(&self.quota_path(), &state);
    }

    /// Local quota estimate for today (Pacific), with limits.
    pub fn quota(&self) -> Value {
        let state = self.quota_state();
        let uploads = state["uploads"].as_u64().unwrap_or(0);
        let searches = state["searches"].as_u64().unwrap_or(0);
        let units = state["units"].as_u64().unwrap_or(0);
        json!({
            "profile": self.profile,
            "date_pacific": state["date"],
            "uploads": { "used": uploads, "limit": 100, "remaining": 100u64.saturating_sub(uploads) },
            "searches": { "used": searches, "limit": 100, "remaining": 100u64.saturating_sub(searches) },
            "units": { "used": units, "limit": 10000, "remaining": 10000u64.saturating_sub(units) },
            "operations": state["operations"],
            "note": "Local estimate recorded by youtube-cli per profile; Google does not expose real usage. Resets at Pacific midnight.",
        })
    }

    /// Compact quota summary for the JSON envelope `meta`.
    pub fn quota_summary(&self) -> Value {
        let state = self.quota_state();
        json!({
            "date_pacific": state["date"],
            "uploads_used": state["uploads"].as_u64().unwrap_or(0),
            "uploads_limit": 100,
            "searches_used": state["searches"].as_u64().unwrap_or(0),
            "searches_limit": 100,
            "units_used": state["units"].as_u64().unwrap_or(0),
            "units_limit": 10000,
        })
    }

    /// Batch video details in one videos.list call (1 unit).
    pub fn videos_get(&self, ids: &[String]) -> Result<Value> {
        if ids.is_empty() {
            return err("at least one video id is required");
        }
        if ids.len() > 50 {
            return err("at most 50 video ids per call");
        }
        let v = self.api(
            "GET",
            "/videos",
            &[
                (
                    "part",
                    "snippet,status,statistics,contentDetails,processingDetails".into(),
                ),
                ("id", ids.join(",")),
            ],
            None,
        )?;
        let items = v["items"].as_array().cloned().unwrap_or_default();
        if ids.len() == 1 {
            return match items.into_iter().next() {
                Some(item) => Ok(item),
                None => err_code("not_found", format!("video not found: {}", ids[0])),
            };
        }
        let found: Vec<&str> = items.iter().filter_map(|i| i["id"].as_str()).collect();
        let missing: Vec<&String> = ids
            .iter()
            .filter(|id| !found.contains(&id.as_str()))
            .collect();
        Ok(json!({
            "videos": items,
            "missing_ids": missing,
            "count": found.len(),
        }))
    }

    /// Processing/publication state summary for one video.
    pub fn video_status(&self, id: &str) -> Result<Value> {
        let v = self.videos_get(&[id.to_string()])?;
        Ok(video_status_value(&v))
    }

    pub fn playlists_list(&self, limit: u32, page_token: Option<&str>) -> Result<Value> {
        let mut query: Vec<(&str, String)> = vec![
            ("part", "snippet,status,contentDetails".into()),
            ("mine", "true".into()),
            ("maxResults", limit.clamp(1, 50).to_string()),
        ];
        if let Some(t) = page_token {
            query.push(("pageToken", t.into()));
        }
        let v = self.api("GET", "/playlists", &query, None)?;
        let playlists: Vec<Value> = v["items"]
            .as_array()
            .map(|items| items.iter().map(playlist_value).collect())
            .unwrap_or_default();
        Ok(json!({
            "playlists": playlists,
            "next_page_token": v["nextPageToken"].as_str(),
            "total_results": v["pageInfo"]["totalResults"].as_u64(),
        }))
    }

    pub fn playlist_create(
        &self,
        title: &str,
        description: &str,
        privacy: &str,
    ) -> Result<Value> {
        if title.trim().is_empty() {
            return err("playlist title is required");
        }
        if !matches!(privacy, "public" | "unlisted" | "private") {
            return err("privacy must be public, unlisted or private");
        }
        let body = json!({
            "snippet": { "title": title, "description": description },
            "status": { "privacyStatus": privacy },
        });
        let v = self.api(
            "POST",
            "/playlists",
            &[("part", "snippet,status,contentDetails".into())],
            Some(body),
        )?;
        Ok(json!({ "created": true, "playlist": playlist_value(&v) }))
    }

    pub fn playlist_update(
        &self,
        id: &str,
        title: Option<&str>,
        description: Option<&str>,
        privacy: Option<&str>,
    ) -> Result<Value> {
        if let Some(p) = privacy {
            if !matches!(p, "public" | "unlisted" | "private") {
                return err("privacy must be public, unlisted or private");
            }
        }
        let current = self.api(
            "GET",
            "/playlists",
            &[("part", "snippet,status".into()), ("id", id.into())],
            None,
        )?;
        let item = current["items"].get(0).ok_or_else(|| {
            YtError::new("not_found", format!("playlist not found: {id}"))
        })?;
        let body = json!({
            "id": id,
            "snippet": {
                "title": title.unwrap_or_else(|| item["snippet"]["title"].as_str().unwrap_or("")),
                "description": description.unwrap_or_else(|| item["snippet"]["description"].as_str().unwrap_or("")),
            },
            "status": {
                "privacyStatus": privacy.unwrap_or_else(|| item["status"]["privacyStatus"].as_str().unwrap_or("private")),
            },
        });
        let v = self.api(
            "PUT",
            "/playlists",
            &[("part", "snippet,status,contentDetails".into())],
            Some(body),
        )?;
        Ok(json!({ "updated": true, "playlist": playlist_value(&v) }))
    }

    pub fn playlist_items_list(
        &self,
        playlist_id: &str,
        limit: u32,
        page_token: Option<&str>,
    ) -> Result<Value> {
        let mut query: Vec<(&str, String)> = vec![
            ("part", "snippet,status,contentDetails".into()),
            ("playlistId", playlist_id.into()),
            ("maxResults", limit.clamp(1, 50).to_string()),
        ];
        if let Some(t) = page_token {
            query.push(("pageToken", t.into()));
        }
        let v = self.api("GET", "/playlistItems", &query, None)?;
        let items: Vec<Value> = v["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|i| {
                        let video_id = i["contentDetails"]["videoId"].as_str();
                        json!({
                            "item_id": i["id"].as_str(),
                            "video_id": video_id,
                            "title": i["snippet"]["title"].as_str(),
                            "position": i["snippet"]["position"].as_u64(),
                            "privacy_status": i["status"]["privacyStatus"].as_str(),
                            "published_at": i["contentDetails"]["videoPublishedAt"].as_str(),
                            "url": video_id.map(|id| format!("https://www.youtube.com/watch?v={id}")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({
            "playlist_id": playlist_id,
            "items": items,
            "next_page_token": v["nextPageToken"].as_str(),
            "total_results": v["pageInfo"]["totalResults"].as_u64(),
        }))
    }

    pub fn playlist_item_add(
        &self,
        playlist_id: &str,
        video_id: &str,
        position: Option<u64>,
    ) -> Result<Value> {
        let mut snippet = json!({
            "playlistId": playlist_id,
            "resourceId": { "kind": "youtube#video", "videoId": video_id },
        });
        if let Some(pos) = position {
            snippet["position"] = json!(pos);
        }
        let v = self.api(
            "POST",
            "/playlistItems",
            &[("part", "snippet,status,contentDetails".into())],
            Some(json!({ "snippet": snippet })),
        )?;
        Ok(json!({
            "added": true,
            "playlist_id": playlist_id,
            "video_id": video_id,
            "item_id": v["id"].as_str(),
        }))
    }

    pub fn playlist_item_remove(&self, item_id: &str) -> Result<Value> {
        self.api("DELETE", "/playlistItems", &[("id", item_id.into())], None)?;
        Ok(json!({ "removed": true, "item_id": item_id }))
    }

    pub fn captions_list(&self, video_id: &str) -> Result<Value> {
        let v = self.api(
            "GET",
            "/captions",
            &[("part", "snippet".into()), ("videoId", video_id.into())],
            None,
        )?;
        let captions: Vec<Value> = v["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|i| {
                        json!({
                            "id": i["id"].as_str(),
                            "video_id": i["snippet"]["videoId"].as_str(),
                            "language": i["snippet"]["language"].as_str(),
                            "name": i["snippet"]["name"].as_str(),
                            "track_kind": i["snippet"]["trackKind"].as_str(),
                            "is_draft": i["snippet"]["isDraft"].as_bool(),
                            "is_auto_synced": i["snippet"]["isAutoSynced"].as_bool(),
                            "status": i["snippet"]["status"].as_str(),
                            "last_updated": i["snippet"]["lastUpdated"].as_str(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({ "video_id": video_id, "captions": captions }))
    }

    pub fn captions_upload(
        &self,
        video_id: &str,
        path: &Path,
        language: &str,
        name: Option<&str>,
        draft: bool,
    ) -> Result<Value> {
        validate_language(language)?;
        let bytes = fs::read(path).map_err(|e| {
            YtError::new("io_error", format!("cannot read {}: {e}", path.display()))
        })?;
        if bytes.is_empty() {
            return err(format!("{} is empty", path.display()));
        }
        let metadata = json!({
            "snippet": {
                "videoId": video_id,
                "language": language,
                "name": name.unwrap_or(language),
                "isDraft": draft,
            }
        });
        let boundary = format!("youtube-cli-{}", random_token(12)?);
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{}\r\n--{boundary}\r\nContent-Type: {}\r\n\r\n",
                metadata,
                caption_mime(path)
            )
            .as_bytes(),
        );
        body.extend_from_slice(&bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let token = self.access_token()?;
        let url = format!("{UPLOAD_BASE}/captions?uploadType=multipart&part=snippet");
        let (status, _, text) = self.raw(
            "POST",
            &url,
            &[
                ("Authorization".into(), format!("Bearer {token}")),
                (
                    "Content-Type".into(),
                    format!("multipart/related; boundary={boundary}"),
                ),
            ],
            RawBody::Bytes(body),
        )?;
        self.record_quota(None, 400, "captions.insert");
        if !(200..300).contains(&status) {
            return Err(api_error(status, &text));
        }
        let v: Value = serde_json::from_str(&text)?;
        Ok(json!({
            "uploaded": true,
            "id": v["id"].as_str(),
            "video_id": video_id,
            "language": language,
            "name": name.unwrap_or(language),
            "is_draft": draft,
        }))
    }

    pub fn captions_delete(&self, id: &str) -> Result<Value> {
        self.api("DELETE", "/captions", &[("id", id.into())], None)?;
        Ok(json!({ "deleted": true, "id": id }))
    }

    /// YouTube Analytics API v2 report. Needs the analytics scope;
    /// profiles authorized before 0.3.0 must re-authorize once.
    pub fn analytics(&self, opts: &AnalyticsOptions) -> Result<Value> {
        let status = self.auth_status();
        if status["authorized"].as_bool().unwrap_or(false)
            && !status["analytics_authorized"].as_bool().unwrap_or(false)
        {
            return Err(YtError::new(
                "insufficient_scope",
                "the stored authorization does not include the YouTube Analytics scope",
            )
            .with_hint(
                "Re-authorize once to grant it: `youtube-cli auth url` then `auth complete '<redirect-url>'` (or `auth login` on desktop). The channel authorization itself stays valid.",
            ));
        }
        let preset = opts.preset.as_deref().unwrap_or("overview");
        let (preset_metrics, preset_dimensions, preset_filters, preset_sort) =
            analytics_preset(preset, opts.video_id.as_deref())?;
        let metrics = opts.metrics.clone().unwrap_or(preset_metrics);
        let dimensions = opts.dimensions.clone().or(preset_dimensions);
        let filters = opts.filters.clone().or(preset_filters);
        let sort = opts.sort.clone().or(preset_sort);
        // Analytics data lags a few days; default to the last 28
        // days ending 3 days ago.
        let today_days = (now_secs() / 86400) as i64;
        let end_days = match &opts.end_date {
            Some(d) => parse_date_days(d)
                .ok_or_else(|| YtError::new("invalid_argument", format!("invalid end_date '{d}': use YYYY-MM-DD")))?,
            None => today_days - 3,
        };
        let start_days = match &opts.start_date {
            Some(d) => parse_date_days(d)
                .ok_or_else(|| YtError::new("invalid_argument", format!("invalid start_date '{d}': use YYYY-MM-DD")))?,
            None => end_days - 27,
        };
        if start_days > end_days {
            return err("start_date must be on or before end_date");
        }
        let mut query: Vec<(&str, String)> = vec![
            ("ids", "channel==MINE".into()),
            ("startDate", format_date(start_days)),
            ("endDate", format_date(end_days)),
            ("metrics", metrics.clone()),
        ];
        if let Some(d) = &dimensions {
            query.push(("dimensions", d.clone()));
        }
        if let Some(f) = &filters {
            query.push(("filters", f.clone()));
        }
        if let Some(s) = &sort {
            query.push(("sort", s.clone()));
        }
        if let Some(max) = opts.max_results {
            query.push(("maxResults", max.clamp(1, 200).to_string()));
        }
        let token = self.access_token()?;
        let qs = query
            .iter()
            .map(|(k, v)| format!("{}={}", k, percent_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let url = format!("{ANALYTICS_BASE}/reports?{qs}");
        let (status, _, text) = self.raw(
            "GET",
            &url,
            &[("Authorization".into(), format!("Bearer {token}"))],
            RawBody::None,
        )?;
        self.record_quota(None, 1, "analytics.reports.query");
        if !(200..300).contains(&status) {
            return Err(api_error(status, &text));
        }
        let v: Value = serde_json::from_str(&text)?;
        Ok(json!({
            "preset": preset,
            "video_id": opts.video_id,
            "start_date": format_date(start_days),
            "end_date": format_date(end_days),
            "metrics": metrics,
            "dimensions": dimensions,
            "column_headers": v["columnHeaders"],
            "rows": v["rows"],
        }))
    }
}

fn playlist_value(v: &Value) -> Value {
    json!({
        "id": v["id"].as_str(),
        "title": v["snippet"]["title"].as_str(),
        "description": v["snippet"]["description"].as_str(),
        "privacy_status": v["status"]["privacyStatus"].as_str(),
        "item_count": v["contentDetails"]["itemCount"].as_u64(),
        "published_at": v["snippet"]["publishedAt"].as_str(),
        "url": v["id"].as_str().map(|id| format!("https://www.youtube.com/playlist?list={id}")),
    })
}

fn video_status_value(v: &Value) -> Value {
    let processing = &v["processingDetails"];
    json!({
        "id": v["id"].as_str(),
        "title": v["snippet"]["title"].as_str(),
        "url": v["id"].as_str().map(|id| format!("https://www.youtube.com/watch?v={id}")),
        "privacy_status": v["status"]["privacyStatus"].as_str(),
        "upload_status": v["status"]["uploadStatus"].as_str(),
        "publish_at": v["status"]["publishAt"].as_str(),
        "failure_reason": v["status"]["failureReason"].as_str(),
        "rejection_reason": v["status"]["rejectionReason"].as_str(),
        "processing_status": processing["processingStatus"].as_str(),
        "processing_progress": processing["processingProgress"].clone(),
        "processing_failure_reason": processing["processingFailureReason"].as_str(),
        "file_details": processing["fileDetails"].clone(),
        "duration": v["contentDetails"]["duration"].as_str(),
        "definition": v["contentDetails"]["definition"].as_str(),
        "dimension": v["contentDetails"]["dimension"].as_str(),
        "made_for_kids": v["status"]["selfDeclaredMadeForKids"].as_bool(),
        "contains_synthetic_media": v["status"]["containsSyntheticMedia"].as_bool(),
        "has_paid_product_placement": v["status"]["hasPaidProductPlacement"].as_bool(),
        "language": v["snippet"]["defaultLanguage"].as_str(),
        "audio_language": v["snippet"]["defaultAudioLanguage"].as_str(),
    })
}

fn caption_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "srt" => "application/x-subrip",
        "vtt" => "text/vtt",
        "sbv" => "text/plain",
        "ttml" | "xml" => "application/ttml+xml",
        _ => "text/plain",
    }
}

enum UploadState {
    Done(Value),
    Resume(u64),
}

fn upload_result(v: Value) -> Value {
    let id = v["id"].as_str().unwrap_or("").to_string();
    json!({
        "uploaded": true,
        "id": id,
        "url": format!("https://www.youtube.com/watch?v={id}"),
        "title": v["snippet"]["title"].as_str(),
        "privacy_status": v["status"]["privacyStatus"].as_str(),
        "video": v,
    })
}

fn backoff(failures: u32) {
    let secs = (1u64 << failures.min(5)).min(30);
    std::thread::sleep(Duration::from_secs(secs));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_validation() {
        assert!(validate_profile("default").is_ok());
        assert!(validate_profile("my-channel_2").is_ok());
        assert!(validate_profile("").is_err());
        assert!(validate_profile("../etc").is_err());
        assert!(validate_profile("a b").is_err());
    }

    #[test]
    fn auth_input_bare_code() {
        let (code, state) = parse_auth_input("  4/0abc  ").unwrap();
        assert_eq!(code, "4/0abc");
        assert!(state.is_none());
    }

    #[test]
    fn auth_input_redirect_url() {
        let (code, state) = parse_auth_input(
            "http://127.0.0.1:8765/?state=xyz&code=4%2F0abc&scope=email",
        )
        .unwrap();
        assert_eq!(code, "4/0abc");
        assert_eq!(state.as_deref(), Some("xyz"));
    }

    #[test]
    fn auth_input_error_and_missing() {
        assert!(parse_auth_input("http://127.0.0.1:8765/?error=access_denied").is_err());
        assert!(parse_auth_input("http://127.0.0.1:8765/?state=xyz").is_err());
        assert!(parse_auth_input("").is_err());
    }

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range_next("bytes=0-8388607"), Some(8388608));
        assert_eq!(parse_range_next("bytes=0-0"), Some(1));
        assert_eq!(parse_range_next("nonsense"), None);
    }

    #[test]
    fn quota_error_is_classified() {
        let body = r#"{"error":{"code":403,"message":"quota","errors":[{"reason":"quotaExceeded"}]}}"#;
        let e = api_error(403, body);
        assert_eq!(e.code, "quota_exceeded");
        assert!(!e.retryable);
        assert!(e.message.contains("daily YouTube API quota"));
        assert!(e.hint.as_deref().unwrap_or("").contains("midnight Pacific"));
        assert_eq!(e.to_json()["code"], "quota_exceeded");
    }

    #[test]
    fn api_errors_classify_by_reason() {
        let body = r#"{"error":{"code":404,"message":"nope","errors":[{"reason":"videoNotFound"}]}}"#;
        assert_eq!(api_error(404, body).code, "not_found");
        let body = r#"{"error":{"code":403,"message":"slow","errors":[{"reason":"rateLimitExceeded"}]}}"#;
        let e = api_error(403, body);
        assert_eq!(e.code, "rate_limited");
        assert!(e.retryable);
    }

    #[test]
    fn percent_roundtrip() {
        let s = "a b/c+d=e&f";
        assert_eq!(percent_decode(&percent_encode(s)), s);
    }

    #[test]
    fn mime_types() {
        assert_eq!(mime_from_extension(Path::new("v.MP4")), "video/mp4");
        assert_eq!(mime_from_extension(Path::new("v.mov")), "video/quicktime");
        assert_eq!(mime_from_extension(Path::new("v.bin")), "application/octet-stream");
    }

    #[test]
    fn upload_option_validation() {
        let dir = std::env::temp_dir().join(format!(
            "youtube-cli-test-{}",
            random_token(6).unwrap()
        ));
        let yt = YouTube::new(dir.clone(), "default").unwrap();
        let mut opts = UploadOptions {
            title: "Hello".into(),
            ..Default::default()
        };
        assert!(yt.resolve_upload(&opts).is_ok());
        opts.privacy = Some("friends".into());
        assert!(yt.resolve_upload(&opts).is_err());
        opts.privacy = Some("public".into());
        opts.title = "x".repeat(101);
        assert!(yt.resolve_upload(&opts).is_err());
        opts.title = "Hello".into();
        opts.tags = vec!["x".repeat(501)];
        assert!(yt.resolve_upload(&opts).is_err());
        let _ = fs::remove_dir_all(&dir);
    }


    #[test]
    fn upload_limit_and_scope_errors_are_classified() {
        let body = r#"{"error":{"code":403,"message":"The user has exceeded the number of videos they may upload.","errors":[{"reason":"uploadLimitExceeded","domain":"youtube.video"}]}}"#;
        let e = api_error(403, body);
        assert_eq!(e.code, "upload_limit_exceeded");
        assert_eq!(e.reason.as_deref(), Some("uploadLimitExceeded"));
        assert!(e.api_message.as_deref().unwrap_or("").contains("exceeded"));
        let body = r#"{"error":{"code":403,"message":"Request had insufficient authentication scopes.","errors":[{"reason":"insufficientPermissions"}]}}"#;
        assert_eq!(api_error(403, body).code, "insufficient_scope");
        // googleapis style (Analytics API)
        let body = r#"{"error":{"code":403,"message":"Insufficient Permission","status":"PERMISSION_DENIED","details":[{"reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#;
        let e = api_error(403, body);
        assert_eq!(e.code, "insufficient_scope");
        assert_eq!(e.http_status, Some(403));
    }

    #[test]
    fn publish_at_parsing_and_validation() {
        // 2027-01-01T00:00:00Z
        assert_eq!(parse_rfc3339_epoch("2027-01-01T00:00:00Z"), Some(1798761600));
        assert_eq!(
            parse_rfc3339_epoch("2026-12-31T18:00:00-06:00"),
            Some(1798761600)
        );
        assert_eq!(parse_rfc3339_epoch("2027-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_epoch("tomorrow"), None);
        assert!(validate_publish_at("2999-01-01T00:00:00Z").is_ok());
        assert!(validate_publish_at("2000-01-01T00:00:00Z").is_err());
    }

    #[test]
    fn pacific_date_and_dst() {
        // 2026-12-30T05:00:00Z is still 2026-12-29 in Pacific (UTC-8).
        assert_eq!(pacific_date(1798614000), "2026-12-29");
        // Summer: UTC-7. 2026-07-01T06:30:00Z -> 2026-06-30 Pacific.
        assert_eq!(pacific_date(1782887400), "2026-06-30");
        assert_eq!(format_date(parse_date_days("2026-02-28").unwrap()), "2026-02-28");
        assert_eq!(parse_date_days("2026-02-31"), None);
    }

    #[test]
    fn quota_costs() {
        assert_eq!(quota_cost("GET", "/search"), (Some("search"), 0, "search.list"));
        assert_eq!(quota_cost("GET", "/videos").1, 1);
        assert_eq!(quota_cost("PUT", "/videos").1, 50);
        assert_eq!(quota_cost("POST", "/playlistItems").1, 50);
        assert_eq!(quota_cost("GET", "/captions").1, 50);
    }

    #[test]
    fn defaults_merge_and_validation() {
        let dir = std::env::temp_dir().join(format!(
            "youtube-cli-test-{}",
            random_token(6).unwrap()
        ));
        let yt = YouTube::new(dir.clone(), "default").unwrap();
        let patch = ProfileDefaults {
            language: Some("es".into()),
            category_id: Some("25".into()),
            ..Default::default()
        };
        yt.set_defaults(&patch).unwrap();
        let defaults = yt.defaults();
        assert_eq!(defaults.language.as_deref(), Some("es"));
        assert_eq!(defaults.category_id.as_deref(), Some("25"));
        // Empty string clears.
        let clear = ProfileDefaults {
            language: Some(String::new()),
            ..Default::default()
        };
        yt.set_defaults(&clear).unwrap();
        assert_eq!(yt.defaults().language, None);
        assert_eq!(yt.defaults().category_id.as_deref(), Some("25"));
        let bad = ProfileDefaults {
            language: Some("not a language!".into()),
            ..Default::default()
        };
        assert!(yt.set_defaults(&bad).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn quota_counter_persists_per_day() {
        let dir = std::env::temp_dir().join(format!(
            "youtube-cli-test-{}",
            random_token(6).unwrap()
        ));
        let yt = YouTube::new(dir.clone(), "default").unwrap();
        yt.record_quota(Some("uploads"), 0, "videos.insert");
        yt.record_quota(Some("search"), 0, "search.list");
        yt.record_quota(None, 50, "videos.update");
        let quota = yt.quota();
        assert_eq!(quota["uploads"]["used"], 1);
        assert_eq!(quota["searches"]["used"], 1);
        assert_eq!(quota["units"]["used"], 50);
        assert_eq!(quota["operations"]["videos.update"], 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tags_and_language_validation() {
        assert_eq!(tags_total_chars(&[]), 0);
        assert_eq!(tags_total_chars(&["ab".into(), "cde".into()]), 6);
        assert!(validate_language("es").is_ok());
        assert!(validate_language("es-419").is_ok());
        assert!(validate_language("en-US").is_ok());
        assert!(validate_language("e").is_err());
        assert!(validate_language("es_MX").is_err());
    }

    #[test]
    fn image_header_dimensions() {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1280u32.to_be_bytes());
        png.extend_from_slice(&720u32.to_be_bytes());
        assert_eq!(image_dimensions(&png), Some((1280, 720, "png")));
        assert_eq!(image_dimensions(b"not an image"), None);
    }

    #[test]
    fn analytics_presets() {
        let (metrics, dimensions, filters, _) =
            analytics_preset("traffic", None).unwrap();
        assert!(metrics.contains("views"));
        assert_eq!(dimensions.as_deref(), Some("insightTrafficSourceType"));
        assert!(filters.is_none());
        assert!(analytics_preset("retention", None).is_err());
        let (_, dimensions, filters, _) =
            analytics_preset("retention", Some("abc123")).unwrap();
        assert_eq!(dimensions.as_deref(), Some("elapsedVideoTimeRatio"));
        assert_eq!(filters.as_deref(), Some("video==abc123"));
        assert!(analytics_preset("nope", None).is_err());
    }

    #[test]
    fn effective_upload_uses_profile_defaults() {
        let dir = std::env::temp_dir().join(format!(
            "youtube-cli-test-{}",
            random_token(6).unwrap()
        ));
        let yt = YouTube::new(dir.clone(), "default").unwrap();
        yt.set_defaults(&ProfileDefaults {
            language: Some("es".into()),
            category_id: Some("25".into()),
            ..Default::default()
        })
        .unwrap();
        let opts = UploadOptions {
            title: "Hola".into(),
            ..Default::default()
        };
        let eff = yt.resolve_upload(&opts).unwrap();
        assert_eq!(eff.language.as_deref(), Some("es"));
        assert_eq!(eff.audio_language.as_deref(), Some("es"));
        assert_eq!(eff.category_id, "25");
        assert_eq!(eff.privacy, "private");
        // publish_at with explicit public privacy is rejected.
        let bad = UploadOptions {
            title: "Hola".into(),
            privacy: Some("public".into()),
            publish_at: Some("2999-01-01T00:00:00Z".into()),
            ..Default::default()
        };
        assert!(yt.resolve_upload(&bad).is_err());
        let _ = fs::remove_dir_all(&dir);
    }


}
