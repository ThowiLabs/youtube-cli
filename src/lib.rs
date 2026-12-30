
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
        let reason = e["errors"][0]["reason"].as_str().unwrap_or("");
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

#[derive(Debug, Clone)]
pub struct UploadOptions {
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub category_id: String,
    pub privacy: String,
    pub made_for_kids: bool,
    pub notify_subscribers: bool,
    /// Optional custom thumbnail image (JPEG/PNG, max 2 MB), set after upload.
    pub thumbnail: Option<PathBuf>,
}

impl Default for UploadOptions {
    fn default() -> Self {
        Self {
            title: String::new(),
            description: String::new(),
            tags: Vec::new(),
            category_id: "22".to_string(),
            privacy: "private".to_string(),
            made_for_kids: false,
            notify_subscribers: false,
            thumbnail: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct VideoUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub category_id: Option<String>,
    pub privacy: Option<String>,
    pub made_for_kids: Option<bool>,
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
            "scope": SCOPE,
        })
    }

    /// Start OAuth: saves PKCE verifier + state, returns the consent URL.
    pub fn begin_auth(&self, redirect_uri: Option<&str>) -> Result<Value> {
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
            ("scope", SCOPE),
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
            "scope": token["scope"].as_str().unwrap_or(SCOPE),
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

    pub fn videos_list(&self, limit: u32, page_token: Option<&str>) -> Result<Value> {
        let channel = self.channel()?;
        let uploads = channel["contentDetails"]["relatedPlaylists"]["uploads"]
            .as_str()
            .unwrap_or("");
        if uploads.is_empty() {
            return err_code("not_found", "channel has no uploads playlist");
        }
        let mut query: Vec<(&str, String)> = vec![
            ("part", "snippet,status,contentDetails".into()),
            ("playlistId", uploads.into()),
            ("maxResults", limit.clamp(1, 50).to_string()),
        ];
        if let Some(t) = page_token {
            query.push(("pageToken", t.into()));
        }
        let v = self.api("GET", "/playlistItems", &query, None)?;
        let videos: Vec<Value> = v["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|i| {
                        json!({
                            "id": i["contentDetails"]["videoId"].as_str()
                                .or_else(|| i["snippet"]["resourceId"]["videoId"].as_str()),
                            "title": i["snippet"]["title"].as_str(),
                            "published_at": i["snippet"]["publishedAt"].as_str(),
                            "privacy_status": i["status"]["privacyStatus"].as_str(),
                            "url": i["contentDetails"]["videoId"].as_str()
                                .map(|id| format!("https://www.youtube.com/watch?v={id}")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({
            "channel_id": channel["id"].as_str(),
            "channel_title": channel["snippet"]["title"].as_str(),
            "videos": videos,
            "next_page_token": v["nextPageToken"].as_str(),
            "total_results": v["pageInfo"]["totalResults"].as_u64(),
        }))
    }

    pub fn video_get(&self, id: &str) -> Result<Value> {
        let v = self.api(
            "GET",
            "/videos",
            &[
                ("part", "snippet,status,statistics,contentDetails".into()),
                ("id", id.into()),
            ],
            None,
        )?;
        match v["items"].get(0) {
            Some(item) => Ok(item.clone()),
            None => err_code("not_found", format!("video not found: {id}")),
        }
    }

    fn validate_upload_options(opts: &UploadOptions) -> Result<()> {
        if opts.title.trim().is_empty() {
            return err("title is required");
        }
        if opts.title.chars().count() > 100 {
            return err("title is longer than 100 characters");
        }
        if opts.description.chars().count() > 5000 {
            return err("description is longer than 5000 characters");
        }
        if !matches!(opts.privacy.as_str(), "public" | "unlisted" | "private") {
            return err("privacy must be public, unlisted or private");
        }
        if opts.category_id.is_empty()
            || !opts.category_id.chars().all(|c| c.is_ascii_digit())
        {
            return err("category must be a numeric YouTube category id (22 = People & Blogs)");
        }
        Ok(())
    }

    /// Validate an upload without sending anything (dry-run).
    pub fn validate_upload(&self, path: &Path, opts: &UploadOptions) -> Result<Value> {
        Self::validate_upload_options(opts)?;
        let meta = fs::metadata(path)
            .map_err(|e| YtError::new("io_error", format!("cannot read {}: {e}", path.display())))?;
        if !meta.is_file() || meta.len() == 0 {
            return err(format!("{} is not a non-empty file", path.display()));
        }
        if let Some(thumbnail) = &opts.thumbnail {
            Self::validate_thumbnail(thumbnail)?;
        }
        let status = self.auth_status();
        Ok(json!({
            "dry_run": true,
            "thumbnail": opts.thumbnail.as_ref().map(|p| p.display().to_string()),
            "file": path.display().to_string(),
            "size_bytes": meta.len(),
            "content_type": mime_from_extension(path),
            "title": opts.title,
            "privacy": opts.privacy,
            "category_id": opts.category_id,
            "made_for_kids": opts.made_for_kids,
            "client_secret_configured": status["client_secret_configured"].as_bool().unwrap_or(false),
            "authorized": status["authorized"].as_bool().unwrap_or(false),
            "profile": self.profile,
        }))
    }

    /// Resumable upload in 8 MiB chunks; `progress(sent, total)` per chunk.
    pub fn upload(
        &self,
        path: &Path,
        opts: &UploadOptions,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Value> {
        Self::validate_upload_options(opts)?;
        if let Some(thumbnail) = &opts.thumbnail {
            // Fail before spending upload quota on a bad thumbnail.
            Self::validate_thumbnail(thumbnail)?;
        }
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
        if opts.notify_subscribers {
            url.push_str("&notifySubscribers=true");
        }
        let metadata = json!({
            "snippet": {
                "title": opts.title,
                "description": opts.description,
                "tags": opts.tags,
                "categoryId": opts.category_id,
            },
            "status": {
                "privacyStatus": opts.privacy,
                "selfDeclaredMadeForKids": opts.made_for_kids,
            },
        });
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
        let session = headers
            .iter()
            .find(|(k, _)| k == "location")
            .map(|(_, v)| v.clone())
            .ok_or("upload session response had no Location header")?;

        let mut offset: u64 = 0;
        let mut failures: u32 = 0;
        loop {
            if offset >= total {
                // All bytes sent but no final response: ask the session.
                match self.upload_status(&session, &token, total)? {
                    UploadState::Done(v) => return Ok(self.finish_upload(v, opts)),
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
                        format!("bytes {}-{}/{}", offset, end - 1, total),
                    ),
                ],
                RawBody::Bytes(buf),
            );
            match result {
                Ok((200, _, body)) | Ok((201, _, body)) => {
                    let v: Value = serde_json::from_str(&body)?;
                    progress(total, total);
                    return Ok(self.finish_upload(v, opts));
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
                        Ok(UploadState::Done(v)) => return Ok(self.finish_upload(v, opts)),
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

    fn validate_thumbnail(path: &Path) -> Result<()> {
        let meta = fs::metadata(path)
            .map_err(|e| YtError::new("io_error", format!("cannot read thumbnail {}: {e}", path.display())))?;
        if !meta.is_file() || meta.len() == 0 {
            return err(format!("thumbnail {} is not a non-empty file", path.display()));
        }
        if meta.len() > 2 * 1024 * 1024 {
            return err("thumbnail is larger than 2 MB (YouTube limit)");
        }
        match mime_from_extension(path) {
            "image/jpeg" | "image/png" => Ok(()),
            _ => err("thumbnail must be a JPEG or PNG image"),
        }
    }

    /// Set a custom thumbnail (thumbnails.set). JPEG/PNG, max 2 MB.
    pub fn set_thumbnail(&self, video_id: &str, path: &Path) -> Result<Value> {
        Self::validate_thumbnail(path)?;
        let bytes = fs::read(path)?;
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
                ("Content-Type".into(), mime_from_extension(path).into()),
            ],
            RawBody::Bytes(bytes),
        )?;
        if !(200..300).contains(&status) {
            return Err(api_error(status, &body));
        }
        let v: Value = serde_json::from_str(&body)?;
        Ok(json!({
            "video_id": video_id,
            "thumbnail_set": true,
            "thumbnails": v["items"][0].clone(),
        }))
    }

    fn finish_upload(&self, v: Value, opts: &UploadOptions) -> Value {
        let mut result = upload_result(v);
        if let Some(thumbnail) = &opts.thumbnail {
            let id = result["id"].as_str().unwrap_or("").to_string();
            match self.set_thumbnail(&id, thumbnail) {
                Ok(th) => result["thumbnail"] = th["thumbnails"].clone(),
                Err(e) => result["thumbnail_error"] = json!(e.to_string()),
            }
        }
        result
    }

    pub fn video_update(&self, id: &str, update: &VideoUpdate) -> Result<Value> {
        let current = self.video_get(id)?;
        let snippet = &current["snippet"];
        let status = &current["status"];
        let privacy = update
            .privacy
            .clone()
            .unwrap_or_else(|| status["privacyStatus"].as_str().unwrap_or("private").into());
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
        if let Some(lang) = snippet["defaultLanguage"].as_str() {
            new_snippet["defaultLanguage"] = json!(lang);
        }
        if let Some(lang) = snippet["defaultAudioLanguage"].as_str() {
            new_snippet["defaultAudioLanguage"] = json!(lang);
        }
        let body = json!({
            "id": id,
            "snippet": new_snippet,
            "status": {
                "privacyStatus": privacy,
                "selfDeclaredMadeForKids": update.made_for_kids
                    .unwrap_or_else(|| status["selfDeclaredMadeForKids"].as_bool().unwrap_or(false)),
            },
        });
        let v = self.api("PUT", "/videos", &[("part", "snippet,status".into())], Some(body))?;
        Ok(json!({
            "updated": true,
            "id": id,
            "url": format!("https://www.youtube.com/watch?v={id}"),
            "video": v,
        }))
    }

    pub fn video_delete(&self, id: &str) -> Result<Value> {
        self.api("DELETE", "/videos", &[("id", id.into())], None)?;
        Ok(json!({ "deleted": true, "id": id }))
    }

    pub fn comments_list(
        &self,
        video_id: &str,
        limit: u32,
        order: &str,
        page_token: Option<&str>,
    ) -> Result<Value> {
        if !matches!(order, "time" | "relevance") {
            return err("order must be time or relevance");
        }
        let mut query: Vec<(&str, String)> = vec![
            ("part", "snippet,replies".into()),
            ("videoId", video_id.into()),
            ("maxResults", limit.clamp(1, 100).to_string()),
            ("order", order.into()),
            ("textFormat", "plainText".into()),
        ];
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
                            "author": top["snippet"]["authorDisplayName"].as_str(),
                            "text": top["snippet"]["textDisplay"].as_str(),
                            "like_count": top["snippet"]["likeCount"].as_u64(),
                            "published_at": top["snippet"]["publishedAt"].as_str(),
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

    pub fn search(&self, query: &str, limit: u32, page_token: Option<&str>) -> Result<Value> {
        if query.trim().is_empty() {
            return err("search query is required");
        }
        let mut params: Vec<(&str, String)> = vec![
            ("part", "snippet".into()),
            ("type", "video".into()),
            ("q", query.into()),
            ("maxResults", limit.clamp(1, 50).to_string()),
        ];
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
            "results": results,
            "next_page_token": v["nextPageToken"].as_str(),
            "total_results": v["pageInfo"]["totalResults"].as_u64(),
        }))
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
        let mut opts = UploadOptions {
            title: "Hello".into(),
            ..Default::default()
        };
        assert!(YouTube::validate_upload_options(&opts).is_ok());
        opts.privacy = "friends".into();
        assert!(YouTube::validate_upload_options(&opts).is_err());
        opts.privacy = "public".into();
        opts.title = "x".repeat(101);
        assert!(YouTube::validate_upload_options(&opts).is_err());
    }
}
