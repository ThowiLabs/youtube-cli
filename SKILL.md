---
name: youtube-cli
description: Use the youtube-cli Rust tool to authorize a YouTube channel and manage it from the terminal or scripts — resumable video uploads with title/description/tags/thumbnail, video list/update/delete, comments list/add/reply/edit/moderate/delete, and search, all with --json output. Use when a user asks to upload, publish, edit or check YouTube videos or comments, or to integrate YouTube Data API v3 into a Rust project via the youtube_core library.
---

# youtube-cli

Standalone Rust CLI + `youtube_core` library for the YouTube Data
API v3. Single static binary, no SDK. OAuth scope:
`https://www.googleapis.com/auth/youtube.force-ssl`.

## Safety rules (read first)

- **Public actions need explicit user approval**: publishing a video
  (`--privacy public`), posting/replying/editing comments, and
  moderating are visible to the world under the user's channel.
  Confirm the exact destination and text first unless the user
  already specified them.
- **Uploads default to `private`.** Keep them private unless the
  user asked for `unlisted` or `public`.
- **Destructive commands are dry-run by default** (`videos delete`,
  `comments delete`, `auth logout`): they only act with `--yes`.
  Show the dry-run result and get approval before adding `--yes`.
- **Never expose secrets**: `client_secret.json`, tokens and OAuth
  codes never go in chat, git, logs or URLs you share. The client
  JSON identifies the app; the user's Google login authorizes the
  channel. Do not embed the client secret in a binary.
- **Quota is finite** (see below). Do not retry quota errors in a
  loop; report and wait for the Pacific-midnight reset.

## Install

Download the binary for the platform from GitHub Releases
(`youtube-cli-<version>-linux-amd64`, `-linux-arm64`,
`-windows-amd64.exe`, `-windows-arm64.exe`) and verify it against
`SHA256SUMS`, or build from source:

```sh
./scripts/build.sh   # binary: target/release/youtube-cli
```

`youtube-cli --version` prints the version; `--help` is the full
command reference.

## Setup (once per channel)

1. Google Cloud Console: create a project, enable **YouTube Data
   API v3**, create an OAuth client of type **Desktop**, download
   its JSON.
2. `youtube-cli auth import <client_secret.json>` — stored in the
   config dir with mode 600.
3. Authorize:
   - Desktop: `youtube-cli auth login` (loopback redirect).
   - Server/headless: `youtube-cli auth url` prints a consent URL;
     the user opens it, accepts, and pastes back the full redirect
     URL; finish with `youtube-cli auth complete '<redirect-url>'`.
     The redirect page itself will not load — that is expected; the
     URL in the address bar is what matters.
4. Verify with `youtube-cli auth status --json` and
   `youtube-cli channel --json`.

Config dir: `--config-dir <dir>`, else `$YOUTUBE_CLI_HOME`, else
`~/.config/youtube-cli`. Layout: `client_secret.json` at the root,
one `profiles/<name>/token.json` per `--profile` (default
`default`), so multiple channels share one client JSON. Access
tokens refresh automatically from the stored refresh token.

**Testing-mode trap:** if the OAuth consent screen is in Testing
mode, only listed test users can authorize and refresh tokens
expire after 7 days (`invalid_grant`). Fix: Google Auth Platform →
Audience → Publish app, then re-authorize once. The client JSON
itself never expires. Unverified apps show a warning screen during
consent; that is fine for personal use.

## Commands

Global flags anywhere: `--json`, `--config-dir <dir>`,
`--profile <name>`. Exit codes: 0 ok, 1 error, 2 usage.

**JSON standard:** with `--json`, stdout is exactly one envelope
object, success or failure; progress stays on stderr.

```json
{"ok": true, "command": "videos.list", "data": {...},
 "meta": {"version": "0.2.0"}}
{"ok": false, "command": "videos.upload",
 "error": {"code": "quota_exceeded", "message": "...",
           "http_status": 403, "reason": "quotaExceeded",
           "retryable": false, "hint": "Quota resets at midnight Pacific..."},
 "meta": {"version": "0.2.0"}}
```

Always parse the envelope: check `ok`, read payload from `data`,
branch on `error.code` (stable: `quota_exceeded`, `rate_limited`,
`auth_expired`, `not_authorized`, `unauthorized`, `forbidden`,
`not_found`, `invalid_argument`, `invalid_request`, `usage_error`,
`network_error`, `api_unavailable`, `api_error`, `io_error`,
`invalid_config`). Respect `retryable`: never retry
`quota_exceeded` the same day; show the user `message` + `hint`.
This envelope is what the ThowiShell plugin consumes.

```sh
youtube-cli channel
youtube-cli videos list [--limit N] [--page-token T]
youtube-cli videos get <video-id>
youtube-cli videos upload <file> --title T [--description D]
    [--tags a,b,c] [--category ID] [--privacy public|unlisted|private]
    [--made-for-kids yes|no] [--notify-subscribers]
    [--thumbnail cover.jpg|png] [--dry-run]
youtube-cli videos update <video-id> [--title T] [--description D]
    [--tags a,b,c] [--category ID] [--privacy P] [--made-for-kids yes|no]
youtube-cli videos thumbnail <video-id> <image.jpg|png>   # max 2 MB
youtube-cli videos delete <video-id> [--yes]              # dry-run default
youtube-cli comments list <video-id> [--limit N] [--order time|relevance]
youtube-cli comments add <video-id> --text "..."
youtube-cli comments reply <comment-id> --text "..."
youtube-cli comments edit <comment-id> --text "..."
youtube-cli comments delete <comment-id> [--yes]          # dry-run default
youtube-cli comments moderate <comment-id> \
    --status published|heldForReview|rejected [--ban-author]
youtube-cli search <query...> [--limit N] [--page-token T]
```

Facts that matter:

- Uploads are resumable in 8 MiB chunks with retry/backoff. Use
  `--dry-run` first to validate file and metadata without spending
  quota. The result JSON carries the video `id` and `url`; if the
  thumbnail fails after a successful upload, the result includes
  `thumbnail_error` — the video still exists.
- Default category is 22 (People & Blogs); 28 is Science &
  Technology. Vertical videos up to 3 minutes become Shorts
  automatically.
- Comment IDs come from `comments list --json`. Replies and edits
  can take a few seconds to appear (eventual consistency) — re-list
  before concluding a post failed, and do not double-post.
- Commenting on a **private** video returns 403 from YouTube. That
  is a platform rule, not an auth failure.
- `videos update` preserves fields you do not pass.

## Quota

Per Google Cloud project per day: 100 `videos.insert` and 100
`search.list` in their own buckets, plus 10,000 units for the rest
(list ≈ 1, insert/update/delete ≈ 50). Resets at midnight Pacific.
No cost and no audit under quota; uploads can go public directly.

## Troubleshooting

- `invalid_grant`: refresh token expired or revoked — usually the
  Testing-mode 7-day expiry. Publish the consent screen and
  re-authorize (setup step 3).
- `quotaExceeded`: daily bucket spent; wait for Pacific midnight.
- 403 on comment creation: the video is private (see above).
- Thumbnail rejected: must be JPEG or PNG, at most 2 MB; validated
  locally before quota is spent.
- Auth works but the wrong channel appears: the user picked a
  different brand account on Google's consent screen; re-authorize
  and pick the right channel, or use a separate `--profile`.

## Library use (Rust)

```rust
use youtube_core::{default_config_dir, UploadOptions, YouTube};

let yt = YouTube::new(default_config_dir(), "default")?;
let channel = yt.channel()?;
let opts = UploadOptions { title: "Hello".into(), ..Default::default() };
let video = yt.upload("video.mp4".as_ref(), &opts, &mut |sent, total| {
    eprintln!("{sent}/{total}");
})?;
```

Every operation returns `serde_json::Value`. The CLI is a thin
front-end over this library; prefer the library when embedding in
another Rust program.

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
plugin data dir. It is a consumer of the CLI, not a requirement;
the standalone CLI is the product.
