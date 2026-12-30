# youtube-cli

Standalone Rust CLI for the YouTube Data API v3 and the YouTube
Analytics API: authorize a channel once, then upload (resumable,
scheduled, with language and disclosure fields), manage videos,
playlists, comments and captions, and read analytics — from the
terminal or from scripts, without opening Studio. Single static
binary, no SDK, no runtime dependencies. The same code is available
as the `youtube_core` library for other Rust projects.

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

`youtube-cli --version` prints the version; `--help` is the full
command reference.

## Setup

1. In [Google Cloud Console](https://console.cloud.google.com/),
   create a project, enable **YouTube Data API v3** and **YouTube
   Analytics API**, and create an OAuth client of type **Desktop**.
   Download its JSON.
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

   Scopes requested: `youtube.force-ssl` and
   `yt-analytics.readonly`. Add `--monetary-scope` to `auth login`
   or `auth url` to also request
   `yt-analytics-monetary.readonly` (revenue metrics, monetized
   channels only). **Profiles authorized before 0.3.1 do not have
   the analytics scope**: re-authorize once with the same flow;
   until then `analytics` fails with code `insufficient_scope` and
   a hint, and everything else keeps working. `auth status` shows
   `analytics_authorized`.

   > If the OAuth consent screen is in **Testing** mode, add the
   > channel account as a test user, and note refresh tokens expire
   > after 7 days. Publish the consent screen to production to avoid
   > that.

4. Set profile defaults so uploads need the minimum (example for a
   Spanish news channel):

   ```sh
   youtube-cli config defaults set --language es --audio-language es --category 25
   youtube-cli config defaults get
   ```

## Usage

```sh
youtube-cli channel
youtube-cli videos list --limit 10
youtube-cli videos list --query "brujo" --privacy private --order date
youtube-cli videos get <id1>,<id2>,<id3>          # one batch call
youtube-cli videos status <video-id>              # processing + failure reasons

# Dry-run first: validates metadata, file, thumbnail, media probe,
# duplicate title; reports every check and the quota estimate.
youtube-cli videos upload video.mp4 --title "Hello" --dry-run

youtube-cli videos upload video.mp4 --title "Hello" \
    --description "..." --tags rust,youtube \
    --language es --audio-language es \
    --synthetic-media yes --paid-promotion no \
    --notify-subscribers=no --thumbnail cover.jpg \
    --playlist-id <playlist-id> --wait-processed
youtube-cli videos upload short.mp4 --title "Short" \
    --publish-at 2026-12-31T18:00:00-06:00        # scheduled; private until then
youtube-cli videos update <video-id> --language es --audio-language es
youtube-cli videos update <video-id> --publish-at 2027-01-01T09:00:00-06:00
youtube-cli videos thumbnail <video-id> cover.jpg # >2 MB auto-compressed
youtube-cli videos delete <video-id>              # dry-run; add --yes

youtube-cli playlists list
youtube-cli playlists create --title "Serie" --privacy public
youtube-cli playlists update <playlist-id> --title "Serie 2"
youtube-cli playlist-items list <playlist-id>
youtube-cli playlist-items add <playlist-id> <video-id>
youtube-cli playlist-items remove <item-id>       # dry-run; add --yes

youtube-cli comments list                         # whole-channel inbox
youtube-cli comments list --moderation-status heldForReview
youtube-cli comments list --search-terms "precio"
youtube-cli comments list <video-id>
youtube-cli comments reply <comment-id> --text "Thanks"
youtube-cli comments moderate <comment-id> --status heldForReview

youtube-cli captions list <video-id>
youtube-cli captions upload <video-id> subs.srt --language es --name "Español"
youtube-cli captions delete <caption-id>          # dry-run; add --yes

youtube-cli search rust tutorial --limit 5
youtube-cli search --mine --query "brujo"         # inside your channel
youtube-cli analytics --preset overview
youtube-cli analytics --preset traffic
youtube-cli analytics --preset retention --video-id <video-id>
youtube-cli analytics --preset daily --start-date 2026-12-01 --end-date 2026-12-28
youtube-cli quota                                 # local quota estimate
```

- Uploads are resumable in 8 MiB chunks with retry/backoff.
  Vertical videos up to 3 minutes are detected as Shorts.
- `publish_at` (`--publish-at`, RFC3339, must be in the future)
  keeps the video private until the scheduled moment; combining it
  with public/unlisted privacy is rejected locally.
- `synthetic_media` is the altered/AI content disclosure
  (`containsSyntheticMedia`); `paid_promotion` is
  `hasPaidProductPlacement`. Both work on upload and update;
  update preserves current values when omitted.
- Language fields are `defaultLanguage` / `defaultAudioLanguage`
  (BCP-47: `es`, `es-419`, `en-US`). On update, an omitted
  language keeps the current one, or falls back to the profile
  default when the video has none — that fixes Studio reverting
  to English.
- Thumbnails over 2 MB are compressed automatically (python3 +
  Pillow if present, else ffmpeg; resized to at most 1280x720
  JPEG). If neither tool works, the error says so with a hint.
- `--wait-processed` polls processing status (default timeout
  600 s, `--wait-timeout <secs>`) and reports the final state,
  including `failure_reason` / `rejection_reason`, instead of
  claiming success while YouTube is still processing.
- The upload result confirms `id`, `url`, `privacy_status`,
  `thumbnail_applied` (the thumbnail is set after processing finishes, so auto-generated frames cannot overwrite it; requesting a thumbnail implies waiting for processing) (and `thumbnail_error` if it failed),
  playlist result (`playlist.added` / `playlist_error`), processing
  state when waited, and `quota_estimate`.
- Destructive commands (`videos delete`, `comments delete`,
  `captions delete`, `playlist-items remove`, `auth logout`) are
  dry-run unless `--yes` is passed.
- Multiple channels: `--profile <name>` keeps a separate token,
  defaults and quota counter per profile, sharing one
  `client_secret.json`. Config dir can be moved with
  `--config-dir <dir>` or `YOUTUBE_CLI_HOME`.

## JSON output standard

With `--json`, stdout carries exactly one JSON envelope object for
every command, success or failure; progress and diagnostics stay on
stderr. That makes the CLI safe to drive from scripts and plugins:

```json
{"ok": true, "command": "videos.list", "data": { "...": "..." },
 "meta": {"version": "0.3.1", "quota": {"uploads_used": 1, "...": "..."}}}
```

```json
{"ok": false, "command": "videos.upload",
 "error": {"code": "quota_exceeded",
           "message": "the daily YouTube API quota for this Google Cloud project is used up",
           "api_message": "<Google's original message, verbatim>",
           "http_status": 403, "reason": "quotaExceeded",
           "retryable": false,
           "hint": "Quota resets at midnight Pacific. Retrying before then will not help; uploads (100/day) and search (100/day) have their own buckets."},
 "meta": {"version": "0.3.1", "quota": { "...": "..." }}}
```

Branch on `error.code`, never on message text. `reason` and
`api_message` are Google's raw values, so quota exhaustion
(`quota_exceeded` / `quotaExceeded`), the per-channel upload limit
(`upload_limit_exceeded` / `uploadLimitExceeded`), a missing scope
(`insufficient_scope`) and a bad file (`invalid_argument`, local)
are always distinguishable. Stable codes: `quota_exceeded`,
`upload_limit_exceeded`, `rate_limited`, `insufficient_scope`,
`auth_expired`, `not_authorized`, `unauthorized`, `forbidden`,
`not_found`, `invalid_argument`, `invalid_request`, `usage_error`,
`network_error`, `api_unavailable`, `api_error`, `oauth_error`,
`upload_session_expired`, `io_error`, `invalid_config`,
`invalid_response`. `retryable` says whether retrying later can
succeed; `hint` says what to do when there is a known remedy;
`details` carries structured extras (e.g. the full dry-run report
when validation fails). Exit codes stay 0 ok, 1 error, 2 usage.
Without `--json`, errors print the same clear message plus the
hint on stderr. `meta.quota` is the local quota summary (below).

## Command reference

Global flags, anywhere on the command line: `--json`,
`--config-dir <dir>`, `--profile <name>`, `--help`, `--version`.

| Command | What it does |
| --- | --- |
| `auth import <file> [--force]` | Store the OAuth client JSON |
| `auth login [--port N] [--monetary-scope]` | Authorize via local loopback |
| `auth url [--monetary-scope]` | Print consent URL (server/headless) |
| `auth complete <code-or-url>` | Finish authorization from redirect URL |
| `auth status` | Configuration, authorization and analytics-scope state |
| `auth logout [--yes]` | Delete stored token (dry-run without `--yes`) |
| `config defaults get` | Show profile upload defaults |
| `config defaults set [flags]` | Set defaults; empty value clears a field |
| `quota` | Local quota estimate for today (Pacific) |
| `channel` | Your channel details |
| `videos list [--query T] [--privacy P] [--order O]` | Uploads, or in-channel search with `--query` |
| `videos get <id>[,<id>...]` | Batch details incl. `processingDetails` |
| `videos status <id>` | Upload/processing state, failure/rejection reasons |
| `videos upload <file> --title T [...]` | Resumable upload (see `--help`) |
| `videos update <id> [...]` | Edit metadata/privacy/language/schedule/disclosures |
| `videos thumbnail <id> <image>` | Set thumbnail (auto-compress >2 MB) |
| `videos delete <id> [--yes]` | Delete (dry-run without `--yes`) |
| `playlists list` | Your playlists |
| `playlists create --title T [--privacy P]` | Create playlist |
| `playlists update <id> [...]` | Rename / description / privacy |
| `playlist-items list <playlist-id>` | Items in a playlist |
| `playlist-items add <playlist-id> <video-id>` | Add video |
| `playlist-items remove <item-id> [--yes]` | Remove item (dry-run default) |
| `comments list [<video-id>] [--moderation-status S] [--search-terms T]` | Per-video threads, or channel inbox without id |
| `comments add <video-id> --text "..."` | Top-level comment |
| `comments reply <comment-id> --text "..."` | Reply |
| `comments edit <comment-id> --text "..."` | Edit your own comment |
| `comments delete <comment-id> [--yes]` | Delete (dry-run without `--yes`) |
| `comments moderate <comment-id> --status S [--ban-author]` | Moderate |
| `captions list <video-id>` | Caption tracks |
| `captions upload <video-id> <file> --language L [--name N] [--draft]` | Upload subtitles (srt/vtt/sbv/ttml) |
| `captions delete <caption-id> [--yes]` | Delete track (dry-run default) |
| `search [<query>] [--channel-id ID] [--mine] [--order O]` | Search videos |
| `analytics [--preset P] [--video-id ID] [--start-date D] [--end-date D] [--metrics M] [--dimensions D]` | Analytics API report |

Analytics presets: `overview` (views, watch hours via
`estimatedMinutesWatched`, `averageViewDuration`,
`averageViewPercentage`, subscribers gained/lost, likes, comments,
shares), `daily` (same core metrics by day), `traffic`
(`insightTrafficSourceType`), `retention` (per video,
`elapsedVideoTimeRatio` + `audienceWatchRatio`), `impressions`
(attempts impressions/CTR — Studio/Reporting metrics the Analytics
API may reject; the raw Google error is returned), `revenue`
(needs `--monetary-scope` authorization). Raw
`--metrics/--dimensions/--filters/--sort` override the preset.
Default range: last 28 days ending 3 days ago (analytics lag).

## Configuration

Config dir resolution: `--config-dir`, else `$YOUTUBE_CLI_HOME`,
else `~/.config/youtube-cli`.

```text
<config-dir>/
  client_secret.json            # OAuth client, mode 600, never in git
  profiles/
    default/
      token.json                # refresh token + granted scopes, mode 600
      defaults.json             # profile upload defaults
      quota.json                # local quota counter (Pacific day)
    <name>/...                  # one folder per --profile
```

Profile defaults fields: `language`, `audio_language`,
`category_id`, `privacy`, `made_for_kids`, `notify_subscribers`.
Explicit command flags always win over defaults; defaults win over
the built-in fallbacks (private, category 22).

## Quota

Per Google Cloud project per day: 100 `videos.insert` and 100
`search.list` in their own buckets, plus 10,000 units for the rest
(list ≈ 1, insert/update/delete ≈ 50, captions insert ≈ 400).
Resets at midnight Pacific. No cost and no audit under quota;
uploads can go public directly.

Google does not expose usage, so youtube-cli keeps a **local
counter per profile** (`quota.json`, Pacific date) recording every
operation it makes, with its bucket/unit cost. `youtube-cli quota`
shows used/limit/remaining and per-operation counts, and every
`--json` envelope carries a compact summary in `meta.quota`. It is
an estimate: calls made by other tools on the same project are not
counted, and it never blocks a call.

Quota-efficient paths: `videos list` without `--query` reads the
uploads playlist (1 unit) instead of search; `videos get` batches
up to 50 ids in one call; the dry-run duplicate check reads the 50
most recent uploads instead of spending search quota. `--query`,
`search --mine` and `search --channel-id` spend the search bucket.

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

Every operation returns `serde_json::Value`; errors are the typed
`YtError` with stable `code`, raw `reason`/`api_message`,
`retryable` and `hint`. `UploadOptions` fields are optional and
fall back to profile defaults.

## ThowiShell plugin (internal)

`plugins/youtube/` in the ThowiShell repo wraps this binary as MCP
tools (`youtube_*`) for use on Dex, pointing `--config-dir` at the
plugin data dir. It exposes the same surface: uploads with
language/schedule/disclosures/playlist/wait, playlists, comment
inbox, analytics, quota, captions and profile defaults. Uploads
and destructive tools are dry-run by default there. It is a
consumer of the CLI, not a requirement.

## Troubleshooting

- **`insufficient_scope`** — the profile was authorized before the
  analytics scope existed. Re-authorize once (`auth url` +
  `auth complete`, or `auth login`); check `auth status` →
  `analytics_authorized`.
- **`invalid_grant` / `auth_expired`** — refresh token expired or
  revoked, usually the Testing-mode 7-day expiry. Publish the
  consent screen (Google Auth Platform → Audience → Publish app)
  and re-authorize once. The client JSON itself never expires.
- **`quota_exceeded`** — a daily bucket is spent; wait for the
  Pacific-midnight reset. `youtube-cli quota` shows the local
  estimate. Not retryable the same day.
- **`upload_limit_exceeded`** — per-channel upload limit, not API
  quota and not a file problem. Wait; verifying the channel raises
  limits.
- **403 creating a comment** — the video is private; YouTube does
  not allow comment threads there. Not an auth failure.
- **Thumbnail rejected** — must be JPEG or PNG. Over 2 MB it is
  compressed automatically when python3+Pillow or ffmpeg is
  available; otherwise the error explains how to resize manually.
- **Dry-run media probe warning** — ffprobe is missing or broken on
  the host; the dry-run reports it as a warning and still validates
  everything else.
- **Wrong channel after authorizing** — a different brand account
  was picked on Google's consent screen. Re-authorize and pick the
  right channel, or keep channels in separate `--profile`s.
- **A reply/edit does not show immediately** — comment visibility
  is eventually consistent; wait a few seconds and re-list before
  posting again.
- **Impressions/CTR preset rejected** — those are Studio/Reporting
  metrics; the Analytics API does not serve them for most channels.
  The raw Google `reason`/`api_message` in the envelope says so.

Not available through the API (Studio only, do not look for it
here): Shorts related video, pinning comments, comment hearts,
community posts, end screens, cards, thumbnail A/B tests, and
pre-publish copyright checks.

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
