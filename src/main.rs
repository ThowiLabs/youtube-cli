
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
use youtube_core::{default_config_dir, UploadOptions, VideoUpdate, YtError, YouTube};

const VERSION: &str = concat!("youtube-cli ", env!("CARGO_PKG_VERSION"));

const HELP: &str = "\
youtube-cli - YouTube Data API v3 from the command line

USAGE:
    youtube-cli [global flags] <command> [options]

GLOBAL FLAGS (anywhere):
    --json                 machine-readable JSON output
    --config-dir <dir>     config directory (default: $YOUTUBE_CLI_HOME
                           or ~/.config/youtube-cli)
    --profile <name>       account profile (default: default)
    --help, --version

SETUP:
    1. In Google Cloud Console, enable YouTube Data API v3 and create
       an OAuth client of type Desktop. Download its JSON.
    2. youtube-cli auth import <client_secret.json>
    3. youtube-cli auth login        (opens the consent flow locally)

AUTH:
    auth import <file> [--force]     store the OAuth client JSON
    auth login [--port <n>]          authorize via local loopback (desktop)
    auth url                         print consent URL (server/headless)
    auth complete <code-or-url>      finish authorization from redirect URL
    auth status                      configuration and authorization state
    auth logout [--yes]              delete stored token (dry-run without --yes)

CHANNEL AND VIDEOS:
    channel                          your channel details
    videos list [--limit <n>] [--page-token <t>]
    videos get <video-id>
    videos upload <file> --title <t> [--description <d>]
        [--tags <a,b,c>] [--category <id>] [--privacy public|unlisted|private]
        [--made-for-kids yes|no] [--notify-subscribers]
        [--thumbnail <image.jpg|png>] [--dry-run]
    videos update <video-id> [--title <t>] [--description <d>]
        [--tags <a,b,c>] [--category <id>] [--privacy <p>]
        [--made-for-kids yes|no]
    videos thumbnail <video-id> <image.jpg|png>
    videos delete <video-id> [--yes] (dry-run without --yes)

COMMENTS:
    comments list <video-id> [--limit <n>] [--order time|relevance]
        [--page-token <t>]
    comments add <video-id> --text <text>
    comments reply <comment-id> --text <text>
    comments edit <comment-id> --text <text>
    comments delete <comment-id> [--yes] (dry-run without --yes)
    comments moderate <comment-id> --status published|heldForReview|rejected
        [--ban-author]

SEARCH:
    search <query...> [--limit <n>] [--page-token <t>]

Notes: default privacy on upload is private; category 22 is
People & Blogs. Vertical videos up to 3 minutes become Shorts
automatically. Exit codes: 0 ok, 1 error, 2 usage.
With --json, stdout is one envelope object:
  {\"ok\": true, \"command\": \"videos.list\", \"data\": {...},
   \"meta\": {\"version\": \"x.y.z\"}}
  {\"ok\": false, \"command\": \"...\", \"error\": {\"code\": \"quota_exceeded\",
   \"message\": \"...\", \"http_status\": 403, \"reason\": \"quotaExceeded\",
   \"retryable\": false, \"hint\": \"...\"}, \"meta\": {...}}
Error codes are stable for scripts: quota_exceeded, rate_limited,
auth_expired, not_authorized, unauthorized, forbidden, not_found,
invalid_argument, invalid_request, usage_error, network_error,
api_unavailable, api_error, io_error, invalid_config.
";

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
];
const BOOL_FLAGS: &[&str] = &["yes", "dry-run", "force", "ban-author", "notify-subscribers"];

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
fn emit_ok(command: &str, value: &Value) {
    let envelope = json!({
        "ok": true,
        "command": command,
        "data": value,
        "meta": { "version": env!("CARGO_PKG_VERSION") },
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&envelope).unwrap_or_else(|_| "{}".into())
    );
}

fn emit_error(command: &str, error: &YtError) {
    let envelope = json!({
        "ok": false,
        "command": command,
        "error": error.to_json(),
        "meta": { "version": env!("CARGO_PKG_VERSION") },
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&envelope).unwrap_or_else(|_| "{}".into())
    );
}

fn command_name(tokens: &[String]) -> String {
    match tokens.first().map(|t| t.as_str()) {
        Some(group @ ("auth" | "videos" | "comments")) => match tokens.get(1) {
            Some(sub) if !sub.starts_with('-') => format!("{group}.{sub}"),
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
    let begin = yt.begin_auth(Some(&redirect))?;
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

fn run(globals: &Globals, tokens: Vec<String>) -> Result<CmdResult, Usage> {
    let yt = YouTube::new(
        globals
            .config_dir
            .clone()
            .unwrap_or_else(default_config_dir),
        &globals.profile,
    )
    .map_err(|e| Usage(e.to_string()))?;

    let cmd_len = match tokens[0].as_str() {
        "search" | "channel" => 1,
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
        ["auth", "url"] => yt.begin_auth(None).map(|v| {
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
                "profile: {}\nconfig_dir: {}\nclient_secret: {}\nauthorized: {}",
                v["profile"].as_str().unwrap_or(""),
                v["config_dir"].as_str().unwrap_or(""),
                if v["client_secret_configured"].as_bool().unwrap_or(false) {
                    "configured"
                } else {
                    "missing (run: youtube-cli auth import <file>)"
                },
                v["authorized"].as_bool().unwrap_or(false),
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
            let limit = parse_limit(&args, 25)?;
            yt.videos_list(limit, args.flag("page-token")).map(|v| {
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
            let id = args.require_pos(0, "video id")?;
            yt.video_get(&id).map(|v| {
                let human = format!(
                    "{}\nhttps://www.youtube.com/watch?v={}\nprivacy: {}\nviews: {}",
                    v["snippet"]["title"].as_str().unwrap_or(""),
                    v["id"].as_str().unwrap_or(""),
                    v["status"]["privacyStatus"].as_str().unwrap_or(""),
                    v["statistics"]["viewCount"].as_str().unwrap_or("?"),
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
            let opts = UploadOptions {
                title,
                description: args.flag("description").unwrap_or("").to_string(),
                tags: split_tags(args.flag("tags")).unwrap_or_default(),
                category_id: args.flag("category").unwrap_or("22").to_string(),
                privacy: args.flag("privacy").unwrap_or("private").to_string(),
                made_for_kids: yes_no(args.flag("made-for-kids"), "made-for-kids")?
                    .unwrap_or(false),
                notify_subscribers: args.has("notify-subscribers"),
                thumbnail: args.flag("thumbnail").map(PathBuf::from),
            };
            let path = PathBuf::from(&file);
            if args.has("dry-run") {
                yt.validate_upload(&path, &opts).map(|v| {
                    let human = format!(
                        "Dry-run OK: {} ({} bytes, {}) as '{}' [{}]; authorized: {}",
                        v["file"].as_str().unwrap_or(""),
                        v["size_bytes"].as_u64().unwrap_or(0),
                        v["content_type"].as_str().unwrap_or(""),
                        v["title"].as_str().unwrap_or(""),
                        v["privacy"].as_str().unwrap_or(""),
                        v["authorized"].as_bool().unwrap_or(false),
                    );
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
                        "Uploaded: {} [{}]",
                        v["url"].as_str().unwrap_or(""),
                        v["privacy_status"].as_str().unwrap_or(""),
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
            };
            if update.title.is_none()
                && update.description.is_none()
                && update.tags.is_none()
                && update.category_id.is_none()
                && update.privacy.is_none()
                && update.made_for_kids.is_none()
            {
                return Err(Usage(
                    "nothing to update: pass at least one of --title/--description/--tags/--category/--privacy/--made-for-kids"
                        .into(),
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
        ["comments", "list"] => {
            let video_id = args.require_pos(0, "video id")?;
            let limit = parse_limit(&args, 20)?;
            yt.comments_list(
                &video_id,
                limit,
                args.flag("order").unwrap_or("time"),
                args.flag("page-token"),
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
        ["search", ..] => {
            let limit = parse_limit(&args, 10)?;
            let query = args.pos.join(" ");
            if query.trim().is_empty() {
                return Err(Usage("missing search query".into()));
            }
            yt.search(&query, limit, args.flag("page-token"))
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
        _ => return Err(Usage("unknown command".into())),
    };
    Ok(result)
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let json_requested = argv.iter().any(|a| a == "--json");
    if argv.is_empty()
        || argv.iter().any(|a| a == "--help" || a == "-h" || a == "help")
    {
        if json_requested && !argv.is_empty() {
            emit_ok("help", &json!({ "help": HELP }));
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
        Ok(Ok((value, human))) => {
            if globals.json {
                emit_ok(&command, &value);
            } else {
                println!("{human}");
            }
            ExitCode::from(0)
        }
        Ok(Err(e)) => {
            if globals.json {
                emit_error(&command, &e);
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
                );
            } else {
                eprintln!("error: {msg}\n\n{HELP}");
            }
            ExitCode::from(2)
        }
    }
}
