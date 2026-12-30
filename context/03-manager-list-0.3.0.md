# 0.3.0 — manager list (channel administration without Studio)

Date: 2026-12-30

## Objective

Implement the channel manager's full list for youtube-cli and the
internal ThowiShell plugin, with CLI/plugin parity, so HirCoir can
be administered without the browser: language per video, scheduled
publishing, synthetic-media and paid-promotion disclosures,
playlists, processing status with wait, in-channel duplicate
search, full dry-run validation, raw Google errors, analytics,
comment inbox, local quota counter, batch video get, captions and
configurable profile defaults with thumbnail auto-compression.

## Decisions

- No new dependencies. Date math (civil calendar, Pacific DST,
  RFC3339 parsing), PNG/JPEG header parsing and quota accounting
  are hand-rolled; thumbnail compression shells out to
  python3+Pillow, then ffmpeg; media probing shells out to ffprobe
  and degrades to a dry-run warning when it is missing/broken.
- `UploadOptions` fields became optional and resolve against
  per-profile defaults (`profiles/<profile>/defaults.json`), then
  built-in fallbacks (private, category 22). The Dex plugin profile
  is configured with language `es`, audio language `es`,
  category `25`.
- `publish_at` forces privacy private until the scheduled moment;
  combining it with explicit public/unlisted is rejected locally.
- Errors keep the typed envelope and now also carry Google's raw
  `reason` and `api_message`, plus `details` for structured extras
  (the dry-run report on validation failure). New codes:
  `upload_limit_exceeded`, `insufficient_scope`.
- Analytics adds the `yt-analytics.readonly` scope to the OAuth
  flow; `--monetary-scope` optionally adds
  `yt-analytics-monetary.readonly`. Existing profiles must
  re-authorize once; until then analytics fails with
  `insufficient_scope` and a hint. Presets: overview, daily,
  traffic, retention, impressions (attempted; Studio/Reporting
  metric the Analytics API may reject), revenue. Raw
  metrics/dimensions override presets.
- Local quota counter per profile and Pacific day
  (`quota.json`): uploads/search buckets plus units, per-operation
  counts, `quota` command and `meta.quota` in every envelope. It is
  an estimate and never blocks a call.
- Quota-cheap paths: uploads playlist instead of search for plain
  listing, batch `videos get` (50 ids, 1 unit), duplicate-title
  check over the 50 most recent uploads instead of search.
- Comment inbox uses `allThreadsRelatedToChannelId` with
  `moderationStatus` (published/heldForReview/likelySpam) and
  `searchTerms`.
- Captions upload uses multipart/related (srt/vtt/sbv/ttml).
- Not implemented because the API cannot: Shorts related video,
  pin comment, comment hearts, community posts, end screens,
  cards, thumbnail A/B tests, pre-publish copyright checks.

## Files

- `src/lib.rs`: typed errors with raw Google fields, defaults,
  quota counter, playlists, captions, analytics, comment inbox,
  batch get/status, dry-run validation, thumbnail compression.
- `src/main.rs`: new commands/flags, envelope `meta.quota`, help.
- `README.md`, `SKILL.md`, `AGENTS.md`: full documentation.
- ThowiShell `plugins/youtube/plugin.json`: parity tools/fields
  (32 tools), dry-run defaults kept.

## Verification

Unit tests cover error classification (quota, upload limit,
insufficient scope in both Google error formats), publish_at
parsing, Pacific date/DST, quota costs and counter persistence,
defaults merge/clear/validation, tags/language validation, image
headers, analytics presets and effective upload resolution.
Live checks are read-only/dry-run against HirCoir; analytics is
expected to return `insufficient_scope` until the owner
re-authorizes. No public or destructive live action was taken.
