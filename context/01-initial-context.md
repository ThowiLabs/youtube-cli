# 01 - Initial context

Date: 2026-12-29

## Goal

A Rust YouTube tool for ThowiLabs: usable as a CLI, as a library
(`youtube_core`) from other Rust projects, and as a ThowiShell plugin
(folder with `plugin.json`, tools `youtube_*`).

## Decisions

- One crate, no workspace: `src/lib.rs` is the library, `src/main.rs`
  is a thin CLI adapter. The ThowiShell plugin wraps the binary.
- No official SDK exists for Rust: OAuth desktop flow and the
  resumable upload are implemented by hand over `ureq` (rustls, ring
  provider, webpki roots) + `serde_json`. No clap: manual parser.
- Single scope: `https://www.googleapis.com/auth/youtube.force-ssl`
  covers upload, delete, manage and comments.
- OAuth with PKCE S256 + state. Two ways to authorize:
  `auth login` (loopback listener, desktop) and `auth url` +
  `auth complete <redirect-url>` (server/headless, e.g. Dex or the
  ThowiShell plugin, where the browser is on another machine).
- Config dir: `--config-dir`, env `YOUTUBE_CLI_HOME`, default
  `~/.config/youtube-cli` (`%APPDATA%\youtube-cli` on Windows).
  `client_secret.json` is shared at the config root; each
  `--profile` (default `default`) keeps its own `token.json` and
  pending-auth state under `profiles/<profile>/`, mode 600 on Unix.
  Secrets never go into git.
- Destructive actions are dry-run by default: `videos delete`,
  `comments delete` and `auth logout` need `--yes`; the plugin maps
  its `confirm` enum onto that. Upload has `--dry-run` validation.
- Uploads are resumable in 8 MiB chunks, honor `308 + Range`,
  query session status and retry with backoff on 429/5xx/network
  errors. Progress goes to stderr; stdout stays machine-readable.
- Every data command supports `--json`; exit codes 0 ok, 1 error,
  2 usage.

## Quota notes (from the API project setup)

- 100 `videos.insert` (uploads) and 100 `search.list` per day in
  their own buckets; 10,000 units/day for the rest. List calls cost
  1 unit, insert/update/delete about 50. Quota resets at midnight
  Pacific. No cost and no audit while under quota; uploads can go
  public directly.
- If the OAuth consent screen stays in Testing mode, refresh tokens
  expire after 7 days. Add the channel account as a test user or
  publish the consent screen to production.
- Shorts are detected automatically: vertical video up to 3 minutes.

## Pending

- Built and verified offline on Dex 2026-12-29: 8 unit tests,
  static release binary, ThowiShell plugin installed and reloaded
  with 16 `youtube_*` tools. The OAuth client JSON is in the plugin
  data dir; live verification is pending the user completing OAuth
  authorization (test user or production consent still applies).
