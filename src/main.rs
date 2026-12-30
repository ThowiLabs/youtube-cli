
//! youtube-cli: standalone CLI for the YouTube Data API v3.
//!
//! Thin adapter over `youtube_core`. Works on its own (desktop OAuth
//! loopback login is the main flow); `--config-dir` also lets other
//! tools, such as a ThowiShell plugin, point it at their own data dir.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use youtube_core::{
    default_config_dir, AnalyticsOptions, ProfileDefaults, UploadOptions, VideoUpdate,
    VideosListOptions, YtError, YouTube,
};

const VERSION: &str = concat!("youtube-cli ", env!("CARGO_PKG_VERSION"));

const HELP: &str = r#"
youtube-cli - YouTube Data API v3 + Analytics from the command line

USAGE:
    youtube-cli [global flags] <command> [options]

GLOBAL FLAGS (anywhere):
    --json                 machine-readable JSON envelope output
    --config-dir <dir>     config directory (default: $YOUTUBE_CLI_HOME
                           or ~/.config/youtube-cli)
    --profile <name>       account profile (default: default)
    --help, --version

SETUP:
    1. In Google Cloud Console, enable YouTube Data API v3 and
       YouTube Analytics API, create an OAuth client of type
       Desktop. Download its JSON.
    2. youtube-cli auth import <client_secret.json>
    3. youtube-cli auth login        (opens the consent flow locally)
    Scopes: youtube.force-ssl + yt-analytics.readonly.
    --monetary-scope also requests yt-analytics-monetary.readonly.

AUTH:
    auth import <file> [--force]     store the OAuth client JSON
    auth login [--port <n>] [--monetary-scope]
    auth url [--monetary-scope]      print consent URL (server/headless)
    auth complete <code-or-url>      finish authorization from redirect URL
    auth status                      configuration and authorization state
    auth logout [--yes]              delete stored token (dry-run without --yes)

PROFILE DEFAULTS AND QUOTA:
    config defaults get              show profile upload defaults
    config defaults set [--language es] [--audio-language es]
        [--category <id>] [--privacy <p>] [--made-for-kids yes|no]
        [--notify-subscribers[=yes|no]]   (empty value clears a field)
    quota                            local quota estimate for today

CHANNEL AND VIDEOS:
    channel                          your channel details
    videos list [--limit <n>] [--page-token <t>] [--query <text>]
        [--privacy public|unlisted|private]
        [--order date|relevance|title|viewCount]
    videos get <id>[,<id>...] [<id>...]   one batch call, processingDetails included
    videos status <video-id>         upload/processing state and failure reasons
    videos upload <file> --title <t> [--description <d>]
        [--tags <a,b,c>] [--category <id>] [--privacy public|unlisted|private]
        [--language <tag>] [--audio-language <tag>]
        [--publish-at <RFC3339>]     schedule; stays private until then
        [--synthetic-media yes|no]   altered/AI content disclosure
        [--paid-promotion yes|no]    paid product placement
        [--made-for-kids yes|no] [--notify-subscribers[=yes|no]]
        [--thumbnail <image.jpg|png>]  >2 MB auto-compressed when possible
        [--playlist-id <id>]         add to playlist after upload
        [--wait-processed] [--wait-timeout <secs>]
        [--dry-run]                  validate everything, warn, upload nothing
    videos update <video-id> [--title <t>] [--description <d>]
        [--tags <a,b,c>] [--category <id>] [--privacy <p>]
        [--language <tag>] [--audio-language <tag>]
        [--publish-at <RFC3339>] [--synthetic-media yes|no]
        [--paid-promotion yes|no] [--made-for-kids yes|no]
    videos thumbnail <video-id> <image.jpg|png>
    videos delete <video-id> [--yes] (dry-run without --yes)

PLAYLISTS:
    playlists list [--limit <n>] [--page-token <t>]
    playlists create --title <t> [--description <d>] [--privacy <p>]
    playlists update <playlist-id> [--title <t>] [--description <d>]
        [--privacy <p>]
    playlist-items list <playlist-id> [--limit <n>] [--page-token <t>]
    playlist-items add <playlist-id> <video-id> [--position <n>]
    playlist-items remove <item-id> [--yes] (dry-run without --yes)

COMMENTS:
    comments list [<video-id>] [--limit <n>] [--order time|relevance]
        [--page-token <t>] [--moderation-status published|heldForReview|likelySpam]
        [--search-terms <text>]
        Without a video id: whole-channel inbox.
    comments add <video-id> --text <text>
    comments reply <comment-id> --text <text>
    comments edit <comment-id> --text <text>
    comments delete <comment-id> [--yes] (dry-run without --yes)
    comments moderate <comment-id> --status published|heldForReview|rejected
        [--ban-author]

CAPTIONS:
    captions list <video-id>
    captions upload <video-id> <file.srt|vtt|sbv|ttml>
        --language <tag> [--name <name>] [--draft]
    captions delete <caption-id> [--yes] (dry-run without --yes)

SEARCH AND ANALYTICS:
    search [<query...>] [--limit <n>] [--page-token <t>]
        [--channel-id <id>] [--mine]
        [--order date|relevance|title|viewCount|rating]
    analytics [--preset overview|daily|traffic|retention|impressions|revenue]
        [--video-id <id>] [--start-date YYYY-MM-DD] [--end-date YYYY-MM-DD]
        [--metrics <a,b>] [--dimensions <a,b>] [--filters <f>]
        [--sort <s>] [--limit <n>]

Notes: upload defaults come from the profile (config defaults),
else private + category 22. Vertical videos up to 3 minutes become
Shorts automatically. Exit codes: 0 ok, 1 error, 2 usage.
With --json, stdout is one envelope object:
  {"ok": true, "command": "videos.list", "data": {...},
   "meta": {"version": "x.y.z", "quota": {...}}}
  {"ok": false, "command": "...", "error": {"code": "quota_exceeded",
   "message": "...", "api_message": "<raw Google message>",
   "http_status": 403, "reason": "quotaExceeded",
   "retryable": false, "hint": "..."}, "meta": {...}}
Error codes are stable for scripts: quota_exceeded,
upload_limit_exceeded, rate_limited, insufficient_scope,
auth_expired, not_authorized, unauthorized, forbidden, not_found,
invalid_argument, invalid_request, usage_error, network_error,
api_unavailable, api_error, io_error, invalid_config.
"#;

struct Globals {
    json: bool,
    config_dir: Option<PathBuf>,
    profile: String,
}

struct Args {
    pos: Vec<String>,
    flags: HashMap<String, Option<String>>,
}

impl Args {
    fn flag(&self, name: &str) -> Option<&str> {
        self.flags.get(name).and_then(|v| v.as_deref())
    }
    fn has(&self, name: &str) -> bool {
        self.flags.contains_key(name)
    }
    fn require_pos(&self, index: usize, what: &str) -> Result<String, Usage> {
        self.pos
            .get(index)
            .cloned()
            .ok_or_else(|| Usage(format!("missing {what}")))
    }
}

struct Usage(String);

const VALUE_FLAGS: &[&str] = &[
    "title",
    "description",
    "tags",
    "category",
    "privacy",
    "made-for-kids",
    "limit",
    "page-token",
    "order",
    "text",
    "status",
    "port",
    "thumbnail",
    "language",
    "audio-language",
    "publish-at",
    "synthetic-media",
    "paid-promotion",
    "playlist-id",
    "wait-timeout",
    "query",
    "channel-id",
    "moderation-status",
    "search-terms",
    "preset",
    "video-id",
    "start-date",
    "end-date",
    "metrics",
    "dimensions",
    "filters",
    "sort",
    "position",
    "name",
];
const BOOL_FLAGS: &[&str] = &[
    "yes",
    "dry-run",
    "force",
    "ban-author",
    "notify-subscribers",
    "wait-processed",
    "mine",
    "monetary-scope",
    "draft",
];

fn parse_args(tokens: &[String]) -> Result<Args, Usage> {
    let mut pos = Vec::new();
    let mut flags: HashMap<String, Option<String>> = HashMap::new();
    let mut i = 0;
    while i < tokens.len() {
        let tok = &tokens[i];
        if let Some(rest) = tok.strip_prefix("--") {
            let (name, inline) = match rest.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (rest, None),
            };
            if BOOL_FLAGS.contains(&name) {
                flags.insert(name.to_string(), inline);
            } else if VALUE_FLAGS.contains(&name) {
                let value = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        tokens
                            .get(i)
                            .cloned()
                            .ok_or_else(|| Usage(format!("--{name} needs a value")))?
                    }
                };
                flags.insert(name.to_string(), Some(value));
            } else {
                return Err(Usage(format!("unknown flag --{name}")));
            }
        } else {
            pos.push(tok.clone());
        }
        i += 1;
    }
    Ok(Args { pos, flags })
}

fn extract_globals(argv: Vec<String>) -> Result<(Globals, Vec<String>), Usage> {
    let mut globals = Globals {
        json: false,
        config_dir: None,
        profile: "default".to_string(),
    };
    let mut rest = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let tok = &argv[i];
        match tok.as_str() {
            "--json" => globals.json = true,
            "--config-dir" => {
                i += 1;
                let v = argv
                    .get(i)
                    .ok_or_else(|| Usage("--config-dir needs a value".into()))?;
                globals.config_dir = Some(PathBuf::from(v));
            }
            "--profile" => {
                i += 1;
                let v = argv
                    .get(i)
                    .ok_or_else(|| Usage("--profile needs a value".into()))?;
                globals.profile = v.clone();
            }
            _ => {
                if let Some(v) = tok.strip_prefix("--config-dir=") {
                    globals.config_dir = Some(PathBuf::from(v));
                } else if let Some(v) = tok.strip_prefix("--profile=") {
                    globals.profile = v.to_string();
                } else {
                    rest.push(tok.clone());
                }
            }
        }
        i += 1;
    }
    Ok((globals, rest))
}

/// Stable JSON envelope for scripts and plugins. With `--json`,
/// stdout carries exactly one JSON object:
/// success: {"ok": true,  "command": "videos.list", "data": {...},
///           "meta": {"version": "x.y.z"}}
/// failure: {"ok": false, "command": "videos.list",
///           "error": {"code": "quota_exceeded", "message": "...",
///                     "http_status": 403, "reason": "quotaExceeded",
///                     "retryable": false, "hint": "..."}}
/// Progress and human diagnostics stay on stderr.
fn emit_ok(command: &str, value: &Value, quota: Option<&Value>) {
    let envelope = json!({
        "ok": true,
        "command": command,
        "data": value,
        "meta": { "version": env!("CARGO_PKG_VERSION"), "quota": quota },
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&envelope).unwrap_or_else(|_| "{}".into())
    );
}

fn emit_error(command: &str, error: &YtError, quota: Option<&Value>) {
    let envelope = json!({
        "ok": false,
        "command": command,
        "error": error.to_json(),
        "meta": { "version": env!("CARGO_PKG_VERSION"), "quota": quota },
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&envelope).unwrap_or_else(|_| "{}".into())
    );
}

fn command_name(tokens: &[String]) -> String {
    match tokens.first().map(|t| t.as_str()) {
        Some(group @ ("auth" | "videos" | "comments" | "playlists" | "playlist-items" | "captions" | "config")) => match tokens.get(1) {
            Some(sub) if !sub.starts_with('-') => format!("{group}.{sub}").replace('-', "_"),
            _ => group.to_string(),
        },
        Some(other) => other.to_string(),
        None => "youtube-cli".to_string(),
    }
}

fn yes_no(value: Option<&str>, flag: &str) -> Result<Option<bool>, Usage> {
    match value {
        None => Ok(None),
        Some("yes") | Some("true") => Ok(Some(true)),
        Some("no") | Some("false") => Ok(Some(false)),
        Some(other) => Err(Usage(format!("--{flag} must be yes or no, got '{other}'"))),
    }
}

fn parse_limit(args: &Args, default: u32) -> Result<u32, Usage> {
    match args.flag("limit") {
        None => Ok(default),
        Some(v) => v
            .parse::<u32>()
            .map_err(|_| Usage(format!("--limit must be a number, got '{v}'"))),
    }
}

fn split_tags(value: Option<&str>) -> Option<Vec<String>> {
    value.map(|v| {
        v.split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect()
    })
}

fn dry_run_value(action: &str, id: &str) -> Value {
    json!({
        "dry_run": true,
        "action": action,
        "id": id,
        "hint": "pass --yes to execute",
    })
}

fn auth_login(yt: &YouTube, globals: &Globals, args: &Args) -> Result<Value, YtError> {
    let port: u16 = match args.flag("port") {
        None => 0,
        Some(v) => v.parse().map_err(|_| format!("--port must be a number, got '{v}'"))?,
    };
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("cannot listen on 127.0.0.1:{port}: {e}"))?;
    let actual_port = listener.local_addr()?.port();
    let redirect = format!("http://127.0.0.1:{actual_port}/");
    let begin = yt.begin_auth_scoped(Some(&redirect), args.has("monetary-scope"))?;
    let url = begin["url"].as_str().unwrap_or("");
    eprintln!("Open this URL in your browser to authorize:\n{url}");
    let _ = open_browser(url);
    eprintln!("Waiting for the redirect on {redirect} ...");
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() > deadline {
                    return Err("timed out waiting for authorization (10 minutes)".into());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(e.into()),
        }
    };
    let mut buf = [0u8; 8192];
    let n = stream.read(&mut buf)?;
    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    let body = "<html><body style=\"font-family:sans-serif\"><h2>Authorization received</h2><p>You can close this tab and return to the terminal.</p></body></html>";
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = globals;
    yt.complete_auth(&path)
}

fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    let (cmd, args): (&str, Vec<&str>) = ("xdg-open", vec![url]);
    #[cfg(target_os = "macos")]
    let (cmd, args): (&str, Vec<&str>) = ("open", vec![url]);
    #[cfg(target_os = "windows")]
    let (cmd, args): (&str, Vec<&str>) = ("rundll32", vec!["url.dll,FileProtocolHandler", url]);
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let (cmd, args): (&str, Vec<&str>) = ("true", vec![]);
    std::process::Command::new(cmd)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

type CmdResult = Result<(Value, String), YtError>;


fn bool_flag(args: &Args, name: &str) -> Result<Option<bool>, Usage> {
    match args.flags.get(name) {
        None => Ok(None),
        Some(None) => Ok(Some(true)),
        Some(Some(v)) => yes_no(Some(v), name),
    }
}

fn run(globals: &Globals, tokens: Vec<String>) -> Result<(CmdResult, Value), Usage> {
    let yt = YouTube::new(
        globals
            .config_dir
            .clone()
            .unwrap_or_else(default_config_dir),
        &globals.profile,
    )
    .map_err(|e| Usage(e.to_string()))?;

    let cmd_len = match tokens[0].as_str() {
        "search" | "channel" | "analytics" | "quota" => 1,
        _ => 2.min(tokens.len()),
    };
    let cmd: Vec<&str> = tokens.iter().take(cmd_len).map(|s| s.as_str()).collect();
    let args = parse_args(&tokens[cmd_len..])?;

    let result: CmdResult = match cmd.as_slice() {
        ["auth", "import"] => {
            let file = args.require_pos(0, "client_secret.json path")?;
            yt.import_client_secret(&PathBuf::from(&file), args.has("force"))
                .map(|v| {
                    let human = format!(
                        "Imported OAuth client (project {}) to {}",
                        v["project_id"].as_str().unwrap_or("unknown"),
                        v["path"].as_str().unwrap_or("")
                    );
                    (v, human)
                })
        }
        ["auth", "login"] => auth_login(&yt, globals, &args).map(|v| {
            let human = format!(
                "Authorized profile '{}'{}",
                v["profile"].as_str().unwrap_or(""),
                v["channel"]["title"]
                    .as_str()
                    .map(|t| format!(" for channel {t}"))
                    .unwrap_or_default()
            );
            (v, human)
        }),
        ["auth", "url"] => yt
            .begin_auth_scoped(None, args.has("monetary-scope"))
            .map(|v| {
                let human = format!(
                    "{}\n\n{}",
                    v["url"].as_str().unwrap_or(""),
                    v["instructions"].as_str().unwrap_or("")
                );
                (v, human)
            }),
        ["auth", "complete"] => {
            let input = args.require_pos(0, "authorization code or redirect URL")?;
            yt.complete_auth(&input).map(|v| {
                let human = format!(
                    "Authorized profile '{}'{}",
                    v["profile"].as_str().unwrap_or(""),
                    v["channel"]["title"]
                        .as_str()
                        .map(|t| format!(" for channel {t}"))
                        .unwrap_or_default()
                );
                (v, human)
            })
        }
        ["auth", "status"] => {
            let v = yt.auth_status();
            let human = format!(
                "profile: {}\nconfig_dir: {}\nclient_secret: {}\nauthorized: {}\nanalytics_authorized: {}",
                v["profile"].as_str().unwrap_or(""),
                v["config_dir"].as_str().unwrap_or(""),
                if v["client_secret_configured"].as_bool().unwrap_or(false) {
                    "configured"
                } else {
                    "missing (run: youtube-cli auth import <file>)"
                },
                v["authorized"].as_bool().unwrap_or(false),
                v["analytics_authorized"].as_bool().unwrap_or(false),
            );
            Ok((v, human))
        }
        ["auth", "logout"] => {
            if args.has("yes") {
                yt.logout().map(|v| (v, "Token deleted.".to_string()))
            } else {
                let v = dry_run_value("auth logout", &globals.profile);
                Ok((v, "Dry-run: pass --yes to delete the stored token.".to_string()))
            }
        }
        ["config", "defaults"] => {
            let action = args.pos.first().map(|s| s.as_str()).unwrap_or("get");
            match action {
                "get" => {
                    let v = yt.defaults_value();
                    let human = format!(
                        "defaults for profile '{}': {}",
                        globals.profile, v["defaults"]
                    );
                    Ok((v, human))
                }
                "set" => {
                    let patch = ProfileDefaults {
                        language: args.flag("language").map(|s| s.to_string()),
                        audio_language: args.flag("audio-language").map(|s| s.to_string()),
                        category_id: args.flag("category").map(|s| s.to_string()),
                        privacy: args.flag("privacy").map(|s| s.to_string()),
                        made_for_kids: yes_no(args.flag("made-for-kids"), "made-for-kids")?,
                        notify_subscribers: bool_flag(&args, "notify-subscribers")?,
                    };
                    yt.set_defaults(&patch).map(|v| {
                        let human = format!(
                            "defaults for profile '{}': {}",
                            globals.profile, v["defaults"]
                        );
                        (v, human)
                    })
                }
                other => {
                    return Err(Usage(format!(
                        "config defaults action must be get or set, got '{other}'"
                    )))
                }
            }
        }
        ["quota"] => {
            let v = yt.quota();
            let human = format!(
                "quota estimate {} (Pacific): uploads {}/100, searches {}/100, units {}/10000",
                v["date_pacific"].as_str().unwrap_or(""),
                v["uploads"]["used"].as_u64().unwrap_or(0),
                v["searches"]["used"].as_u64().unwrap_or(0),
                v["units"]["used"].as_u64().unwrap_or(0),
            );
            Ok((v, human))
        }
        ["channel"] => yt.channel().map(|v| {
            let human = format!(
                "{} ({})\nsubscribers: {}\nvideos: {}",
                v["snippet"]["title"].as_str().unwrap_or(""),
                v["id"].as_str().unwrap_or(""),
                v["statistics"]["subscriberCount"].as_str().unwrap_or("?"),
                v["statistics"]["videoCount"].as_str().unwrap_or("?"),
            );
            (v, human)
        }),
        ["videos", "list"] => {
            let opts = VideosListOptions {
                limit: parse_limit(&args, 25)?,
                page_token: args.flag("page-token").map(|s| s.to_string()),
                query: args.flag("query").map(|s| s.to_string()),
                privacy: args.flag("privacy").map(|s| s.to_string()),
                order: args.flag("order").unwrap_or("date").to_string(),
            };
            yt.videos_list(&opts).map(|v| {
                let mut human = String::new();
                if let Some(videos) = v["videos"].as_array() {
                    for video in videos {
                        human.push_str(&format!(
                            "{}  [{}]  {}\n",
                            video["id"].as_str().unwrap_or(""),
                            video["privacy_status"].as_str().unwrap_or(""),
                            video["title"].as_str().unwrap_or(""),
                        ));
                    }
                }
                (v, human.trim_end().to_string())
            })
        }
        ["videos", "get"] => {
            if args.pos.is_empty() {
                return Err(Usage("missing video id".into()));
            }
            let ids: Vec<String> = args
                .pos
                .iter()
                .flat_map(|p| p.split(',').map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect();
            yt.videos_get(&ids).map(|v| {
                let human = if let Some(videos) = v["videos"].as_array() {
                    videos
                        .iter()
                        .map(|video| {
                            format!(
                                "{}  [{}]  {}  views: {}",
                                video["id"].as_str().unwrap_or(""),
                                video["status"]["privacyStatus"].as_str().unwrap_or(""),
                                video["snippet"]["title"].as_str().unwrap_or(""),
                                video["statistics"]["viewCount"].as_str().unwrap_or("?"),
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    format!(
                        "{}\nhttps://www.youtube.com/watch?v={}\nprivacy: {}\nviews: {}",
                        v["snippet"]["title"].as_str().unwrap_or(""),
                        v["id"].as_str().unwrap_or(""),
                        v["status"]["privacyStatus"].as_str().unwrap_or(""),
                        v["statistics"]["viewCount"].as_str().unwrap_or("?"),
                    )
                };
                (v, human)
            })
        }
        ["videos", "status"] => {
            let id = args.require_pos(0, "video id")?;
            yt.video_status(&id).map(|v| {
                let human = format!(
                    "{} [{}] upload: {} processing: {}{}{}",
                    v["title"].as_str().unwrap_or(""),
                    v["privacy_status"].as_str().unwrap_or(""),
                    v["upload_status"].as_str().unwrap_or(""),
                    v["processing_status"].as_str().unwrap_or(""),
                    v["failure_reason"]
                        .as_str()
                        .map(|r| format!(" failure: {r}"))
                        .unwrap_or_default(),
                    v["rejection_reason"]
                        .as_str()
                        .map(|r| format!(" rejection: {r}"))
                        .unwrap_or_default(),
                );
                (v, human)
            })
        }
        ["videos", "upload"] => {
            let file = args.require_pos(0, "video file")?;
            let title = args
                .flag("title")
                .map(|s| s.to_string())
                .or_else(|| {
                    PathBuf::from(&file)
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                })
                .unwrap_or_default();
            let wait_timeout: Option<u64> = match args.flag("wait-timeout") {
                None => None,
                Some(v) => Some(
                    v.parse()
                        .map_err(|_| Usage(format!("--wait-timeout must be seconds, got '{v}'")))?,
                ),
            };
            let opts = UploadOptions {
                title,
                description: args.flag("description").unwrap_or("").to_string(),
                tags: split_tags(args.flag("tags")).unwrap_or_default(),
                category_id: args.flag("category").map(|s| s.to_string()),
                privacy: args.flag("privacy").map(|s| s.to_string()),
                made_for_kids: yes_no(args.flag("made-for-kids"), "made-for-kids")?,
                notify_subscribers: bool_flag(&args, "notify-subscribers")?,
                thumbnail: args.flag("thumbnail").map(PathBuf::from),
                language: args.flag("language").map(|s| s.to_string()),
                audio_language: args.flag("audio-language").map(|s| s.to_string()),
                publish_at: args.flag("publish-at").map(|s| s.to_string()),
                synthetic_media: yes_no(args.flag("synthetic-media"), "synthetic-media")?,
                paid_promotion: yes_no(args.flag("paid-promotion"), "paid-promotion")?,
                playlist_id: args.flag("playlist-id").map(|s| s.to_string()),
                wait_processed_secs: if args.has("wait-processed") || wait_timeout.is_some() {
                    Some(wait_timeout.unwrap_or(600))
                } else {
                    None
                },
            };
            let path = PathBuf::from(&file);
            if args.has("dry-run") {
                yt.validate_upload(&path, &opts).map(|v| {
                    let mut human = format!(
                        "Dry-run {}: {} ({} bytes) as '{}' [{}]",
                        if v["valid"].as_bool().unwrap_or(false) {
                            "OK"
                        } else {
                            "FAILED"
                        },
                        v["file"].as_str().unwrap_or(""),
                        v["size_bytes"].as_u64().unwrap_or(0),
                        v["effective"]["title"].as_str().unwrap_or(""),
                        v["effective"]["privacy"].as_str().unwrap_or(""),
                    );
                    if let Some(warnings) = v["warnings"].as_array() {
                        for w in warnings {
                            human.push_str(&format!("\nwarning: {}", w.as_str().unwrap_or("")));
                        }
                    }
                    (v, human)
                })
            } else {
                let mut last_pct = u64::MAX;
                let mut progress = |sent: u64, total: u64| {
                    let pct = if total == 0 { 100 } else { sent * 100 / total };
                    if pct != last_pct {
                        last_pct = pct;
                        eprint!("\ruploading: {pct}% ({sent}/{total} bytes)");
                        let _ = std::io::stderr().flush();
                    }
                };
                let uploaded = yt.upload(&path, &opts, &mut progress);
                eprintln!();
                uploaded.map(|v| {
                    let human = format!(
                        "Uploaded: {} [{}] thumbnail_applied: {}",
                        v["url"].as_str().unwrap_or(""),
                        v["privacy_status"].as_str().unwrap_or(""),
                        v["thumbnail_applied"].as_bool().unwrap_or(false),
                    );
                    (v, human)
                })
            }
        }
        ["videos", "update"] => {
            let id = args.require_pos(0, "video id")?;
            let update = VideoUpdate {
                title: args.flag("title").map(|s| s.to_string()),
                description: args.flag("description").map(|s| s.to_string()),
                tags: split_tags(args.flag("tags")),
                category_id: args.flag("category").map(|s| s.to_string()),
                privacy: args.flag("privacy").map(|s| s.to_string()),
                made_for_kids: yes_no(args.flag("made-for-kids"), "made-for-kids")?,
                language: args.flag("language").map(|s| s.to_string()),
                audio_language: args.flag("audio-language").map(|s| s.to_string()),
                publish_at: args.flag("publish-at").map(|s| s.to_string()),
                synthetic_media: yes_no(args.flag("synthetic-media"), "synthetic-media")?,
                paid_promotion: yes_no(args.flag("paid-promotion"), "paid-promotion")?,
            };
            if update.title.is_none()
                && update.description.is_none()
                && update.tags.is_none()
                && update.category_id.is_none()
                && update.privacy.is_none()
                && update.made_for_kids.is_none()
                && update.language.is_none()
                && update.audio_language.is_none()
                && update.publish_at.is_none()
                && update.synthetic_media.is_none()
                && update.paid_promotion.is_none()
            {
                return Err(Usage(
                    "nothing to update: pass at least one field flag (see --help)".into(),
                ));
            }
            yt.video_update(&id, &update)
                .map(|v| (v, format!("Updated {id}")))
        }
        ["videos", "thumbnail"] => {
            let id = args.require_pos(0, "video id")?;
            let image = args.require_pos(1, "thumbnail image")?;
            yt.set_thumbnail(&id, &PathBuf::from(&image))
                .map(|v| (v, format!("Thumbnail set for {id}")))
        }
        ["videos", "delete"] => {
            let id = args.require_pos(0, "video id")?;
            if args.has("yes") {
                yt.video_delete(&id)
                    .map(|v| (v, format!("Deleted video {id}")))
            } else {
                let v = dry_run_value("videos delete", &id);
                Ok((v, format!("Dry-run: pass --yes to delete video {id}.")))
            }
        }
        ["playlists", "list"] => {
            let limit = parse_limit(&args, 25)?;
            yt.playlists_list(limit, args.flag("page-token")).map(|v| {
                let mut human = String::new();
                if let Some(playlists) = v["playlists"].as_array() {
                    for playlist in playlists {
                        human.push_str(&format!(
                            "{}  [{}]  {} ({} items)\n",
                            playlist["id"].as_str().unwrap_or(""),
                            playlist["privacy_status"].as_str().unwrap_or(""),
                            playlist["title"].as_str().unwrap_or(""),
                            playlist["item_count"].as_u64().unwrap_or(0),
                        ));
                    }
                }
                (v, human.trim_end().to_string())
            })
        }
        ["playlists", "create"] => {
            let title = args
                .flag("title")
                .ok_or_else(|| Usage("missing --title".into()))?;
            yt.playlist_create(
                title,
                args.flag("description").unwrap_or(""),
                args.flag("privacy").unwrap_or("private"),
            )
            .map(|v| {
                let human = format!(
                    "Created playlist {} ({})",
                    v["playlist"]["title"].as_str().unwrap_or(""),
                    v["playlist"]["id"].as_str().unwrap_or(""),
                );
                (v, human)
            })
        }
        ["playlists", "update"] => {
            let id = args.require_pos(0, "playlist id")?;
            yt.playlist_update(
                &id,
                args.flag("title"),
                args.flag("description"),
                args.flag("privacy"),
            )
            .map(|v| (v, format!("Updated playlist {id}")))
        }
        ["playlist-items", "list"] => {
            let playlist_id = args.require_pos(0, "playlist id")?;
            let limit = parse_limit(&args, 25)?;
            yt.playlist_items_list(&playlist_id, limit, args.flag("page-token"))
                .map(|v| {
                    let mut human = String::new();
                    if let Some(items) = v["items"].as_array() {
                        for item in items {
                            human.push_str(&format!(
                                "{}  {}  {}\n",
                                item["position"].as_u64().unwrap_or(0),
                                item["video_id"].as_str().unwrap_or(""),
                                item["title"].as_str().unwrap_or(""),
                            ));
                        }
                    }
                    (v, human.trim_end().to_string())
                })
        }
        ["playlist-items", "add"] => {
            let playlist_id = args.require_pos(0, "playlist id")?;
            let video_id = args.require_pos(1, "video id")?;
            let position: Option<u64> = match args.flag("position") {
                None => None,
                Some(v) => Some(
                    v.parse()
                        .map_err(|_| Usage(format!("--position must be a number, got '{v}'")))?,
                ),
            };
            yt.playlist_item_add(&playlist_id, &video_id, position)
                .map(|v| (v, format!("Added {video_id} to playlist {playlist_id}")))
        }
        ["playlist-items", "remove"] => {
            let item_id = args.require_pos(0, "playlist item id")?;
            if args.has("yes") {
                yt.playlist_item_remove(&item_id)
                    .map(|v| (v, format!("Removed playlist item {item_id}")))
            } else {
                let v = dry_run_value("playlist-items remove", &item_id);
                Ok((
                    v,
                    format!("Dry-run: pass --yes to remove playlist item {item_id}."),
                ))
            }
        }
        ["comments", "list"] => {
            let limit = parse_limit(&args, 20)?;
            yt.comments_list(
                args.pos.first().map(|s| s.as_str()),
                limit,
                args.flag("order").unwrap_or("time"),
                args.flag("page-token"),
                args.flag("moderation-status"),
                args.flag("search-terms"),
            )
            .map(|v| {
                let mut human = String::new();
                if let Some(comments) = v["comments"].as_array() {
                    for c in comments {
                        human.push_str(&format!(
                            "{}  {}: {}\n",
                            c["id"].as_str().unwrap_or(""),
                            c["author"].as_str().unwrap_or(""),
                            c["text"].as_str().unwrap_or("").replace('\n', " "),
                        ));
                    }
                }
                (v, human.trim_end().to_string())
            })
        }
        ["comments", "add"] => {
            let video_id = args.require_pos(0, "video id")?;
            let text = args
                .flag("text")
                .ok_or_else(|| Usage("missing --text".into()))?;
            yt.comment_add(&video_id, text)
                .map(|v| (v, "Comment posted.".to_string()))
        }
        ["comments", "reply"] => {
            let parent_id = args.require_pos(0, "comment id")?;
            let text = args
                .flag("text")
                .ok_or_else(|| Usage("missing --text".into()))?;
            yt.comment_reply(&parent_id, text)
                .map(|v| (v, "Reply posted.".to_string()))
        }
        ["comments", "edit"] => {
            let id = args.require_pos(0, "comment id")?;
            let text = args
                .flag("text")
                .ok_or_else(|| Usage("missing --text".into()))?;
            yt.comment_update(&id, text)
                .map(|v| (v, format!("Edited comment {id}")))
        }
        ["comments", "delete"] => {
            let id = args.require_pos(0, "comment id")?;
            if args.has("yes") {
                yt.comment_delete(&id)
                    .map(|v| (v, format!("Deleted comment {id}")))
            } else {
                let v = dry_run_value("comments delete", &id);
                Ok((v, format!("Dry-run: pass --yes to delete comment {id}.")))
            }
        }
        ["comments", "moderate"] => {
            let id = args.require_pos(0, "comment id")?;
            let status = args
                .flag("status")
                .ok_or_else(|| Usage("missing --status".into()))?;
            yt.comment_moderate(&id, status, args.has("ban-author"))
                .map(|v| (v, format!("Comment {id} -> {status}")))
        }
        ["captions", "list"] => {
            let video_id = args.require_pos(0, "video id")?;
            yt.captions_list(&video_id).map(|v| {
                let mut human = String::new();
                if let Some(captions) = v["captions"].as_array() {
                    for caption in captions {
                        human.push_str(&format!(
                            "{}  {}  {} draft: {}\n",
                            caption["id"].as_str().unwrap_or(""),
                            caption["language"].as_str().unwrap_or(""),
                            caption["name"].as_str().unwrap_or(""),
                            caption["is_draft"].as_bool().unwrap_or(false),
                        ));
                    }
                }
                (v, human.trim_end().to_string())
            })
        }
        ["captions", "upload"] => {
            let video_id = args.require_pos(0, "video id")?;
            let file = args.require_pos(1, "caption file")?;
            let language = args
                .flag("language")
                .ok_or_else(|| Usage("missing --language".into()))?;
            yt.captions_upload(
                &video_id,
                &PathBuf::from(&file),
                language,
                args.flag("name"),
                args.has("draft"),
            )
            .map(|v| (v, format!("Captions uploaded for {video_id}")))
        }
        ["captions", "delete"] => {
            let id = args.require_pos(0, "caption id")?;
            if args.has("yes") {
                yt.captions_delete(&id)
                    .map(|v| (v, format!("Deleted caption {id}")))
            } else {
                let v = dry_run_value("captions delete", &id);
                Ok((v, format!("Dry-run: pass --yes to delete caption {id}.")))
            }
        }
        ["search", ..] => {
            let limit = parse_limit(&args, 10)?;
            let query = args.pos.join(" ");
            yt.search(
                &query,
                limit,
                args.flag("page-token"),
                args.flag("channel-id"),
                args.has("mine"),
                args.flag("order").unwrap_or("relevance"),
            )
            .map(|v| {
                let mut human = String::new();
                if let Some(results) = v["results"].as_array() {
                    for r in results {
                        human.push_str(&format!(
                            "{}  {} ({})\n",
                            r["id"].as_str().unwrap_or(""),
                            r["title"].as_str().unwrap_or(""),
                            r["channel_title"].as_str().unwrap_or(""),
                        ));
                    }
                }
                (v, human.trim_end().to_string())
            })
        }
        ["analytics"] => {
            let opts = AnalyticsOptions {
                preset: args.flag("preset").map(|s| s.to_string()),
                video_id: args.flag("video-id").map(|s| s.to_string()),
                start_date: args.flag("start-date").map(|s| s.to_string()),
                end_date: args.flag("end-date").map(|s| s.to_string()),
                metrics: args.flag("metrics").map(|s| s.to_string()),
                dimensions: args.flag("dimensions").map(|s| s.to_string()),
                filters: args.flag("filters").map(|s| s.to_string()),
                sort: args.flag("sort").map(|s| s.to_string()),
                max_results: match args.flag("limit") {
                    None => None,
                    Some(v) => Some(
                        v.parse()
                            .map_err(|_| Usage(format!("--limit must be a number, got '{v}'")))?,
                    ),
                },
            };
            yt.analytics(&opts).map(|v| {
                let human = format!(
                    "analytics {} {}..{} metrics: {}\nrows: {}",
                    v["preset"].as_str().unwrap_or(""),
                    v["start_date"].as_str().unwrap_or(""),
                    v["end_date"].as_str().unwrap_or(""),
                    v["metrics"].as_str().unwrap_or(""),
                    v["rows"],
                );
                (v, human)
            })
        }
        _ => return Err(Usage("unknown command".into())),
    };
    let quota = yt.quota_summary();
    Ok((result, quota))
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let json_requested = argv.iter().any(|a| a == "--json");
    if argv.is_empty()
        || argv.iter().any(|a| a == "--help" || a == "-h" || a == "help")
    {
        if json_requested && !argv.is_empty() {
            emit_ok("help", &json!({ "help": HELP }), None);
        } else {
            print!("{HELP}");
        }
        return ExitCode::from(0);
    }
    if argv.iter().any(|a| a == "--version" || a == "-V" || a == "version") {
        if json_requested {
            emit_ok(
                "version",
                &json!({ "name": "youtube-cli", "version": env!("CARGO_PKG_VERSION") }),
                None,
            );
        } else {
            println!("{VERSION}");
        }
        return ExitCode::from(0);
    }
    let (globals, tokens) = match extract_globals(argv) {
        Ok(v) => v,
        Err(Usage(msg)) => {
            if json_requested {
                emit_error(
                    "youtube-cli",
                    &YtError::new("usage_error", msg)
                        .with_hint("Run `youtube-cli --help` for usage."),
                    None,
                );
            } else {
                eprintln!("error: {msg}\n\n{HELP}");
            }
            return ExitCode::from(2);
        }
    };
    if tokens.is_empty() {
        print!("{HELP}");
        return ExitCode::from(2);
    }
    let command = command_name(&tokens);
    match run(&globals, tokens) {
        Ok((Ok((value, human)), quota)) => {
            if globals.json {
                emit_ok(&command, &value, Some(&quota));
            } else {
                println!("{human}");
            }
            ExitCode::from(0)
        }
        Ok((Err(e), quota)) => {
            if globals.json {
                emit_error(&command, &e, Some(&quota));
            } else {
                eprintln!("error: {}", e.message);
                if let Some(hint) = &e.hint {
                    eprintln!("hint: {hint}");
                }
            }
            ExitCode::from(1)
        }
        Err(Usage(msg)) => {
            if globals.json {
                emit_error(
                    &command,
                    &YtError::new("usage_error", msg)
                        .with_hint("Run `youtube-cli --help` for usage."),
                    None,
                );
            } else {
                eprintln!("error: {msg}\n\n{HELP}");
            }
            ExitCode::from(2)
        }
    }
}
