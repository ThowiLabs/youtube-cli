
# youtube-cli

Standalone Rust CLI for the YouTube Data API v3: authorize a channel
once, then upload (resumable), manage videos and moderate comments
from the terminal or from scripts. Single static binary, no SDK, no
runtime dependencies. The same code is available as the
`youtube_core` library for other Rust projects.

## Install

Download the binary for your platform from
[GitHub Releases](https://github.com/ThowiLabs/youtube-cli/releases)
and verify it against `SHA256SUMS`:

| Asset | Platform |
| --- | --- |
| `youtube-cli-<version>-linux-amd64` | Linux x86-64, static musl |
| `youtube-cli-<version>-linux-arm64` | Linux ARM64, static musl |
| `youtube-cli-<version>-windows-amd64.exe` | Windows x86-64, system DLLs only |
| `youtube-cli-<version>-windows-arm64.exe` | Windows ARM64, system DLLs only |

Or build from source:

```sh
./scripts/build.sh        # cargo build --release + size/sha256
# binary: target/release/youtube-cli
```

`youtube-cli --version` prints the version; `--help` is the
full command reference.

## Setup

1. In [Google Cloud Console](https://console.cloud.google.com/),
   create a project, enable **YouTube Data API v3**, and create an
   OAuth client of type **Desktop**. Download its JSON.
2. Import it (stored in the config dir, mode 600, never in git):

   ```sh
   youtube-cli auth import ~/Downloads/client_secret_....json
   ```

3. Authorize the channel account:

   ```sh
   youtube-cli auth login
   ```

   This opens Google's consent page and catches the redirect on a
   local loopback port. If the channel is a brand account, pick the
   channel on Google's screen. The refresh token is stored under
   `~/.config/youtube-cli/profiles/default/` (mode 600); later
   commands refresh access tokens automatically.

   On a server or headless machine, use the manual variant instead:

   ```sh
   youtube-cli auth url                       # prints the consent URL
   # open it anywhere, accept, copy the full redirect URL from the
   # browser address bar (the page itself will not load), then:
   youtube-cli auth complete 'http://127.0.0.1:8765/?code=...&state=...'
   ```

   > If the OAuth consent screen is in **Testing** mode, add the
   > channel account as a test user, and note refresh tokens expire
   > after 7 days. Publish the consent screen to production to avoid
   > that.

## Usage

```sh
youtube-cli channel
youtube-cli videos list --limit 10
youtube-cli videos upload video.mp4 --title "Hello" \
    --description "..." --tags rust,youtube --privacy unlisted
youtube-cli videos upload short.mp4 --title "Short" --privacy public --dry-run
youtube-cli videos upload video.mp4 --title "Hello" --thumbnail cover.jpg
youtube-cli videos thumbnail <video-id> cover.jpg   # JPEG/PNG, max 2 MB
youtube-cli videos update <video-id> --privacy public
youtube-cli videos delete <video-id>            # dry-run; add --yes
youtube-cli comments list <video-id>
youtube-cli comments add <video-id> --text "First!"
youtube-cli comments reply <comment-id> --text "Thanks"
youtube-cli comments edit <comment-id> --text "Corrected text"
youtube-cli comments moderate <comment-id> --status heldForReview
youtube-cli search rust tutorial --limit 5
```

- `--json` on any command for the standard envelope described
  below. Exit codes: 0 ok, 1 error, 2 usage.
- Uploads are resumable in 8 MiB chunks with retry/backoff. Default
  privacy is `private`; category `22` (People & Blogs) by default.
  Vertical videos up to 3 minutes are detected as Shorts.
- Destructive commands (`videos delete`, `comments delete`,
  `auth logout`) are dry-run unless `--yes` is passed.
- Multiple channels: `--profile <name>` keeps a separate token per
  profile, sharing one `client_secret.json`. Config dir can be moved
  with `--config-dir <dir>` or `YOUTUBE_CLI_HOME`.

## JSON output standard

With `--json`, stdout carries exactly one JSON envelope object for
every command, success or failure; progress and diagnostics stay on
stderr. That makes the CLI safe to drive from scripts and plugins:

```json
{"ok": true, "command": "videos.list", "data": { "...": "..." },
 "meta": {"version": "0.2.0"}}
```

```json
{"ok": false, "command": "videos.upload",
 "error": {"code": "quota_exceeded",
           "message": "the daily YouTube API quota for this Google Cloud project is used up",
           "http_status": 403, "reason": "quotaExceeded",
           "retryable": false,
           "hint": "Quota resets at midnight Pacific. Retrying before then will not help; uploads (100/day) and search (100/day) have their own buckets."},
 "meta": {"version": "0.2.0"}}
```

Branch on `error.code`, never on message text. Stable codes:
`quota_exceeded`, `rate_limited`, `auth_expired`, `not_authorized`,
`unauthorized`, `forbidden`, `not_found`, `invalid_argument`,
`invalid_request`, `usage_error`, `network_error`,
`api_unavailable`, `api_error`, `oauth_error`,
`upload_session_expired`, `io_error`, `invalid_config`,
`invalid_response`. `retryable` says whether retrying later can
succeed; `hint` says what to do when there is a known remedy.
Exit codes stay 0 ok, 1 error, 2 usage. Without `--json`, errors
print the same clear message plus the hint on stderr.

## Command reference

Global flags, anywhere on the command line: `--json`,
`--config-dir <dir>`, `--profile <name>`, `--help`, `--version`.

| Command | What it does |
| --- | --- |
| `auth import <file> [--force]` | Store the OAuth client JSON |
| `auth login [--port <n>]` | Authorize via local loopback (desktop) |
| `auth url` | Print consent URL (server/headless) |
| `auth complete <code-or-url>` | Finish authorization from redirect URL |
| `auth status` | Configuration and authorization state |
| `auth logout [--yes]` | Delete stored token (dry-run without `--yes`) |
| `channel` | Your channel details |
| `videos list [--limit N] [--page-token T]` | List your uploads |
| `videos get <video-id>` | One video's metadata and status |
| `videos upload <file> --title T [...]` | Resumable upload (see `--help`) |
| `videos update <video-id> [...]` | Edit metadata/privacy, preserves the rest |
| `videos thumbnail <video-id> <image>` | Set custom thumbnail (JPEG/PNG, max 2 MB) |
| `videos delete <video-id> [--yes]` | Delete (dry-run without `--yes`) |
| `comments list <video-id> [--limit N] [--order time\|relevance]` | Comment threads |
| `comments add <video-id> --text "..."` | Top-level comment |
| `comments reply <comment-id> --text "..."` | Reply to a comment |
| `comments edit <comment-id> --text "..."` | Edit your own comment |
| `comments delete <comment-id> [--yes]` | Delete (dry-run without `--yes`) |
| `comments moderate <comment-id> --status published\|heldForReview\|rejected [--ban-author]` | Moderate a comment |
| `search <query...> [--limit N] [--page-token T]` | Search YouTube |

Upload options: `--description`, `--tags a,b,c`, `--category <id>`
(default 22, People & Blogs; 28 is Science & Technology),
`--privacy public|unlisted|private` (default `private`),
`--made-for-kids yes|no`, `--notify-subscribers`,
`--thumbnail <image>`, `--dry-run` (validate without uploading).
If the thumbnail fails after a successful upload, the result JSON
includes `thumbnail_error`; the video still exists.

## Configuration

Config dir resolution: `--config-dir`, else `$YOUTUBE_CLI_HOME`,
else `~/.config/youtube-cli`.

```text
<config-dir>/
  client_secret.json          # OAuth client, mode 600, never in git
  profiles/
    default/token.json        # refresh token, mode 600
    <name>/token.json         # one per --profile
```

Profiles let several channels share one client JSON. Access tokens
are refreshed automatically; you authorize once per profile.

## Quota

Per Google Cloud project and day: 100 uploads (`videos.insert`) and
100 `search.list` calls in their own buckets, plus 10,000 units for
the rest (list = 1, insert/update/delete ≈ 50). Resets at midnight
Pacific. Under quota there is no cost and no audit; uploads can go
public directly.

## Library

```rust
use youtube_core::{default_config_dir, UploadOptions, YouTube};

let yt = YouTube::new(default_config_dir(), "default")?;
let channel = yt.channel()?;
let opts = UploadOptions { title: "Hello".into(), ..Default::default() };
let video = yt.upload("video.mp4".as_ref(), &opts, &mut |sent, total| {
    eprintln!("{sent}/{total}");
})?;
```

Every operation returns `serde_json::Value`.

## ThowiShell plugin (internal)

`plugins/youtube/` in the ThowiShell repo wraps this binary as MCP
tools (`youtube_*`) for use on Dex, pointing `--config-dir` at the
plugin data dir. It is a consumer of the CLI, not a requirement.

## Troubleshooting

- **`invalid_grant`** — refresh token expired or revoked, usually
  the Testing-mode 7-day expiry. Publish the consent screen
  (Google Auth Platform → Audience → Publish app) and re-authorize
  once. The client JSON itself never expires.
- **`quotaExceeded`** — a daily bucket is spent; wait for the
  Pacific-midnight reset.
- **403 creating a comment** — the video is private; YouTube does
  not allow comment threads there. Not an auth failure.
- **Thumbnail rejected** — must be JPEG or PNG, at most 2 MB;
  validated locally before any quota is spent.
- **Wrong channel after authorizing** — a different brand account
  was picked on Google's consent screen. Re-authorize and pick the
  right channel, or keep channels in separate `--profile`s.
- **A reply/edit does not show immediately** — comment visibility
  is eventually consistent; wait a few seconds and re-list before
  posting again.

## Releases and versioning

`Cargo.toml` version is the single source of truth and the git tag
is `v<version>`. Bump the version, commit, push (CI green), then run
the Release workflow with that version or push the matching tag:
it builds the four platform binaries, creates the tag and publishes
the release with `SHA256SUMS`. No prereleases, and a published
version cannot be released again. The Rust toolchain is pinned in
the workflows. Full process: `context/02-releases.md`.

## Documentation map

- `README.md` — this file, for users.
- `SKILL.md` — instructions for AI agents using the tool.
- `AGENTS.md` — rules for agents/contributors changing the code.
- `context/` — project decisions and release process.

## License

MIT
