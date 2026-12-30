
# youtube-cli

Standalone Rust CLI for the YouTube Data API v3: authorize a channel
once, then upload (resumable), manage videos and moderate comments
from the terminal or from scripts. Single static binary, no SDK, no
runtime dependencies. The same code is available as the
`youtube_core` library for other Rust projects.

## Build

```sh
./scripts/build.sh        # cargo build --release + size/sha256
# binary: target/release/youtube-cli
```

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

- `--json` on any command for machine-readable output (progress and
  errors go to stderr). Exit codes: 0 ok, 1 error, 2 usage.
- Uploads are resumable in 8 MiB chunks with retry/backoff. Default
  privacy is `private`; category `22` (People & Blogs) by default.
  Vertical videos up to 3 minutes are detected as Shorts.
- Destructive commands (`videos delete`, `comments delete`,
  `auth logout`) are dry-run unless `--yes` is passed.
- Multiple channels: `--profile <name>` keeps a separate token per
  profile, sharing one `client_secret.json`. Config dir can be moved
  with `--config-dir <dir>` or `YOUTUBE_CLI_HOME`.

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

## License

MIT
