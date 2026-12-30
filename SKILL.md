---
name: youtube-cli
description: Use the youtube-cli Rust tool to authorize a YouTube channel and manage it without Studio — resumable and scheduled uploads with language, synthetic-media and paid-promotion disclosures, thumbnail auto-compression, playlists, video processing status, whole-channel comment inbox and moderation, captions, in-channel duplicate search, local quota counter, and YouTube Analytics reports, all with a standard --json envelope. Use when a user asks to upload, schedule, publish, edit or check YouTube videos, playlists, comments, captions or analytics, or to integrate YouTube Data/Analytics APIs into a Rust project via the youtube_core library.
---

# youtube-cli

Standalone Rust CLI + `youtube_core` library for the YouTube Data
API v3 and Analytics API. Single static binary, no SDK. OAuth
scopes: `youtube.force-ssl` + `yt-analytics.readonly`
(`yt-analytics-monetary.readonly` only with `--monetary-scope`).

On Dex, the ThowiShell plugin exposes the same surface as
`youtube_*` MCP tools (upload/update with all fields, playlists,
comment inbox, analytics, quota, captions, profile defaults).
Prefer the plugin tools when available; the CLI is the product and
the fallback. Plugin profile defaults are already configured:
language `es`, audio language `es`, category `25` (News).

## Safety rules (read first)

- **Public actions need explicit user approval**: publishing a video
  (`--privacy public`), posting/replying/editing comments, creating
  public playlists, and moderating are visible under the user's
  channel. Confirm the exact destination and text first unless the
  user already specified them.
- **Uploads default to the profile defaults, else `private`.**
  Keep them private unless the user asked for `unlisted`/`public`
  or a scheduled `publish_at`.
- **Always dry-run uploads first** (`--dry-run` in CLI,
  `confirm: "dry-run"` in the plugin): it validates metadata, file,
  thumbnail, media probe and duplicate title, and reports warnings
  plus the quota estimate without spending upload quota.
- **Destructive commands are dry-run by default** (`videos delete`,
  `comments delete`, `captions delete`, `playlist-items remove`,
  `auth logout`): they only act with `--yes` / `confirm`. Show the
  dry-run result and get approval before executing.
- **Never expose secrets**: `client_secret.json`, tokens and OAuth
  codes never go in chat, git, logs or URLs you share. The client
  JSON identifies the app; the user's Google login authorizes the
  channel. Do not embed the client secret in a binary.
- **Quota is finite**: check `youtube_quota` / `youtube-cli quota`
  before bulk work. Respect `error.retryable`: never retry
  `quota_exceeded` the same day.

## Install

Download the binary for the platform from GitHub Releases
(`youtube-cli-<version>-linux-amd64`, `-linux-arm64`,
`-windows-amd64.exe`, `-windows-arm64.exe`) and verify it against
`SHA256SUMS`, or build from source with `./scripts/build.sh`.
`youtube-cli --version` prints the version; `--help` is the full
command reference.

## Setup (once per channel)

1. Google Cloud Console: enable **YouTube Data API v3** and
   **YouTube Analytics API**, create an OAuth client of type
   **Desktop**, download its JSON.
2. `youtube-cli auth import <client_secret.json>`
3. Authorize: `auth login` on desktop, or `auth url` +
   `auth complete '<redirect-url>'` on a server. The redirect page
   itself will not load; the URL in the address bar is what matters.
4. Verify `auth status --json` (including `analytics_authorized`)
   and `channel --json`.
5. Set profile defaults, e.g.
   `config defaults set --language es --audio-language es --category 25`.

**Reauthorization for analytics:** profiles authorized before 0.3.1
lack `yt-analytics.readonly`. `analytics` then fails with code
`insufficient_scope` and a hint; everything else keeps working.
The user must re-authorize once (`auth url`/`auth login`, same
channel) — an agent cannot do this step for them. Revenue metrics
additionally need `--monetary-scope` at authorization time.

**Testing-mode trap:** if the OAuth consent screen is in Testing
mode, only listed test users can authorize and refresh tokens
expire after 7 days (`auth_expired`). Fix: Google Auth Platform →
Audience → Publish app, then re-authorize once. The client JSON
itself never expires.

Config dir: `--config-dir`, else `$YOUTUBE_CLI_HOME`, else
`~/.config/youtube-cli`. Per profile: `token.json`,
`defaults.json`, `quota.json` under `profiles/<name>/`.

## JSON standard

With `--json`, stdout is exactly one envelope object, success or
failure; progress stays on stderr. The plugin returns the same
envelope.

```json
{"ok": true, "command": "videos.list", "data": {...},
 "meta": {"version": "0.3.1", "quota": {"uploads_used": 1, "units_used": 42}}}
{"ok": false, "command": "videos.upload",
 "error": {"code": "quota_exceeded", "message": "...",
           "api_message": "<raw Google message>",
           "http_status": 403, "reason": "quotaExceeded",
           "retryable": false, "hint": "Quota resets at midnight Pacific..."},
 "meta": {"version": "0.3.1", "quota": {...}}}
```

Always parse the envelope: check `ok`, read payload from `data`,
branch on `error.code` (stable: `quota_exceeded`,
`upload_limit_exceeded`, `rate_limited`, `insufficient_scope`,
`auth_expired`, `not_authorized`, `unauthorized`, `forbidden`,
`not_found`, `invalid_argument`, `invalid_request`, `usage_error`,
`network_error`, `api_unavailable`, `api_error`, `io_error`,
`invalid_config`). `reason` + `api_message` are Google's raw
values: use them to distinguish quota exhaustion from the
per-channel upload limit from a bad local file. Show the user
`message` + `hint`. Exit codes: 0 ok, 1 error, 2 usage.

## Commands

Global flags anywhere: `--json`, `--config-dir <dir>`,
`--profile <name>`.

```sh
youtube-cli channel
youtube-cli config defaults get|set [--language es] [--audio-language es]
    [--category 25] [--privacy P] [--made-for-kids yes|no]
    [--notify-subscribers[=yes|no]]
youtube-cli quota
youtube-cli videos list [--limit N] [--query T] [--privacy P]
    [--order date|relevance|title|viewCount] [--page-token T]
youtube-cli videos get <id>[,<id>...]        # batch, processingDetails
youtube-cli videos status <id>               # processing/failure state
youtube-cli videos upload <file> --title T [--description D]
    [--tags a,b,c] [--category ID] [--privacy P]
    [--language es] [--audio-language es]
    [--publish-at 2026-12-31T18:00:00-06:00]
    [--synthetic-media yes|no] [--paid-promotion yes|no]
    [--made-for-kids yes|no] [--notify-subscribers[=yes|no]]
    [--thumbnail cover.jpg] [--playlist-id ID]
    [--wait-processed] [--wait-timeout SECS] [--dry-run]
youtube-cli videos update <id> [same metadata flags as upload]
youtube-cli videos thumbnail <id> <image>
youtube-cli videos delete <id> [--yes]
youtube-cli playlists list|create|update
youtube-cli playlist-items list|add|remove
youtube-cli comments list [<video-id>] [--moderation-status S]
    [--search-terms T] [--order time|relevance] [--limit N]
youtube-cli comments add|reply|edit|delete|moderate
youtube-cli captions list <video-id>
youtube-cli captions upload <video-id> <file> --language es [--name N] [--draft]
youtube-cli captions delete <caption-id> [--yes]
youtube-cli search [<query>] [--mine] [--channel-id ID] [--order O]
youtube-cli analytics [--preset overview|daily|traffic|retention|impressions|revenue]
    [--video-id ID] [--start-date D] [--end-date D]
    [--metrics M] [--dimensions D] [--filters F] [--sort S]
```

Plugin equivalents: `youtube_videos_upload/update` (all fields,
dry-run by default), `youtube_videos_list` (query/privacy/order),
`youtube_videos_get` (comma-separated ids), `youtube_videos_status`,
`youtube_playlists_list/create/update`,
`youtube_playlist_items_list/add/remove`, `youtube_comments_list`
(inbox when `video_id` omitted, `moderation_status`,
`search_terms`), `youtube_captions_list/upload/delete`,
`youtube_search` (`mine`, `channel_id`), `youtube_analytics`,
`youtube_quota`, `youtube_config_defaults_get/set`.

## How to use the new capabilities

- **Language:** profile defaults already set `es`/`es` on Dex, so
  uploads get `defaultLanguage`/`defaultAudioLanguage` without
  flags. Pass `--language/--audio-language` to override. On update,
  omitted language keeps the current value or falls back to the
  profile default when the video has none — use
  `videos update <id> --language es --audio-language es` to fix a
  video Studio reverted to English.
- **Scheduled publishing:** `--publish-at <RFC3339 future>` on
  upload or update. Privacy is forced private until that moment;
  combining with public/unlisted is rejected locally. Ideal for
  leaving Shorts scheduled. Confirm the timezone offset with the
  user; do not guess it.
- **Disclosures:** `--synthetic-media yes` when the content is
  altered/AI-generated, `--paid-promotion yes` for paid product
  placement. Ask the user when unsure; these are legal disclosures,
  never invent them.
- **Notify subscribers:** `--notify-subscribers[=yes|no]` on
  upload; profile default can set it. Shorts scheduled with
  publish_at notify at publication time per YouTube behavior.
- **Playlists:** `--playlist-id` on upload adds after upload; if
  that step fails the result carries `playlist_error` and the video
  still exists — report both. Manage with `playlists` /
  `playlist-items`; item removal is dry-run by default.
- **Processing status:** after an important upload use
  `--wait-processed` (or poll `videos status`) and report the real
  final state: `processed`, or `failed`/`rejected` with
  `failure_reason`/`rejection_reason`. Never report "published"
  while `upload_status` is still `uploaded` and processing.
- **Duplicate check:** dry-run warns on an exact title match among
  the 50 most recent uploads. For deeper checks use
  `videos list --query "<title>"` (spends search quota) or
  `search --mine --query ...`.
- **Comment inbox:** `comments list` without a video id lists the
  whole channel; filter `--moderation-status heldForReview` or
  `likelySpam` for the moderation queue, `--search-terms` to find
  text. Each comment carries its `video_id`.
- **Quota counter:** `youtube_quota` before bulk operations;
  `meta.quota` rides along in every envelope. It is a local
  estimate per profile/Pacific day (uploads 100, search 100,
  units 10,000). Prefer quota-cheap paths: `videos list` without
  `--query` (1 unit), batch `videos get` (1 unit for 50 ids).
- **Analytics:** presets `overview` (views, watch time, average
  view duration/percentage, subscribers gained/lost), `daily`,
  `traffic` (sources), `retention` (per video, needs `--video-id`),
  `impressions` (attempts impressions/CTR; Analytics API may
  reject — report the raw error, do not fabricate numbers),
  `revenue` (needs monetary scope). Raw
  `--metrics/--dimensions/--filters` override presets. Default
  range is the last 28 days ending 3 days ago. If the result is
  `insufficient_scope`, tell the user to re-authorize once; do not
  retry.
- **Captions:** list before uploading to avoid duplicates; upload
  srt/vtt/sbv/ttml with `--language` and a display `--name`;
  `--draft` keeps the track unpublished. Deletion is dry-run by
  default.
- **Profile defaults:** read with `config defaults get` before
  assuming upload values; change only with user approval. Empty
  value clears a field (`--language=`).
- **Thumbnail compression:** over 2 MB is auto-compressed
  (Pillow/ffmpeg) to at most 1280x720 JPEG; the result reports
  `thumbnail_applied` (the thumbnail is set after processing finishes, so auto-generated frames cannot overwrite it; requesting a thumbnail implies waiting for processing) and `thumbnail_compressed`. Dry-run warns
  when compression will happen.

Facts that matter:

- Upload result confirms `id`, `url`, `privacy_status`,
  `thumbnail_applied`, playlist result, processing state when
  waited, and `quota_estimate`.
- Default category comes from the profile (25 on Dex), else 22.
  Vertical videos up to 3 minutes become Shorts automatically.
- Commenting on a **private** video returns 403 from YouTube. That
  is a platform rule, not an auth failure.
- Replies/edits can take seconds to appear (eventual consistency);
  re-list before concluding a post failed, never double-post.
- Not available via API (Studio only): Shorts related video, pin
  comment, comment hearts, community posts, end screens, cards,
  thumbnail A/B tests, pre-publish copyright checks. Say so instead
  of trying.

## Quota

Per Google Cloud project per day: 100 uploads and 100 searches in
their own buckets, plus 10,000 units for the rest (list ≈ 1,
insert/update/delete ≈ 50, captions insert ≈ 400). Resets at
Pacific midnight. The local counter (`quota` command, `meta.quota`)
estimates usage per profile; calls from other tools on the same
project are not counted.

## Troubleshooting

- `insufficient_scope`: re-authorize once for analytics (see Setup).
- `auth_expired` / `invalid_grant`: Testing-mode 7-day expiry or
  revoked; publish consent screen, re-authorize.
- `quota_exceeded`: wait for Pacific midnight; check `quota`.
- `upload_limit_exceeded`: per-channel limit, not quota/file.
- 403 on comment creation: the video is private.
- Thumbnail error: JPEG/PNG only; >2 MB auto-compresses when
  Pillow/ffmpeg exists, else resize to 1280x720 under 2 MB.
- Dry-run ffprobe warning: probe tool missing/broken on the host;
  validation still covers metadata, file and thumbnail.
- Wrong channel after authorizing: brand account picked on
  Google's screen; re-authorize or use separate `--profile`s.

## Library use (Rust)

```rust
use youtube_core::{default_config_dir, UploadOptions, YouTube};

let yt = YouTube::new(default_config_dir(), "default")?;
let opts = UploadOptions {
    title: "Hello".into(),
    language: Some("es".into()),
    publish_at: Some("2026-12-31T18:00:00-06:00".into()),
    ..Default::default()
};
let video = yt.upload("video.mp4".as_ref(), &opts, &mut |sent, total| {
    eprintln!("{sent}/{total}");
})?;
```

Every operation returns `serde_json::Value`; errors are typed
`YtError` (stable `code`, raw `reason`/`api_message`, `retryable`,
`hint`). Optional `UploadOptions` fields fall back to profile
defaults. The CLI is a thin front-end over this library.

## Releases and versioning

`Cargo.toml` version is the single source of truth; the tag is
`v<version>`. To release: bump the version, commit, push (CI must
be green), then run the Release workflow with that version or push
the matching tag. It builds linux/windows × amd64/arm64 (static
musl, MinGW — never MSVC), creates the tag, and publishes the
release with `SHA256SUMS`. No prereleases; a published version
cannot be released again. The Rust toolchain version is pinned in
the workflows. Details: `context/02-releases.md`.

## ThowiShell plugin (internal)

On Dex, `plugins/youtube/` in the ThowiShell repo wraps this binary
as `youtube_*` MCP tools for agents, pointing `--config-dir` at the
plugin data dir. Uploads and destructive tools are dry-run by
default there. It is a consumer of the CLI, not a requirement; the
standalone CLI is the product.
