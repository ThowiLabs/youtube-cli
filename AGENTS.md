# AGENTS.md

Guidance for AI agents and contributors working on this repo.

- Read `SKILL.md` for how the tool is used, `README.md` for user
  documentation, and `context/` for project decisions
  (`01-initial-context.md`, `02-releases.md`,
  `03-manager-list-0.3.0.md`).
- The standalone CLI is the product. The ThowiShell plugin is an
  internal consumer; never couple the CLI to ThowiShell. Every CLI
  capability must be exposed in the plugin manifest with the same
  fields (parity), and vice versa.
- Code, comments, docs and commit messages in English.
- Keep dependencies minimal: no SDK, no clap, no chrono, no image
  crate. `ureq` + `rustls` (ring), `serde_json`, `sha2`,
  `getrandom` are the current set; justify any addition. Date math,
  PNG/JPEG header parsing and quota accounting are hand-rolled on
  purpose. Thumbnail compression and media probing shell out to
  local tools (python3+Pillow, ffmpeg, ffprobe) and degrade to a
  clear warning/error when they are missing — never a hard
  dependency.
- Safety invariants: uploads default to private (or the profile
  default the owner configured), destructive commands dry-run
  without `--yes`, secrets and tokens never in git or logs, config
  files mode 600 on Unix. Scheduled uploads stay private until
  `publishAt`. Disclosure fields (`containsSyntheticMedia`,
  `hasPaidProductPlacement`) are only set from explicit options.
- The `--json` envelope (`ok`/`command`/`data`/`error`/`meta`,
  with `meta.quota`), stable error codes, raw Google
  `reason`/`api_message`, and exit codes (0 ok, 1 error, 2 usage)
  are a public contract for scripts and the ThowiShell plugin; do
  not break them silently. Breaking changes bump the minor version.
- OAuth scopes are part of the contract: adding a scope means
  existing profiles need one reauthorization, so errors must say
  so (`insufficient_scope` + hint) and docs must explain it.
- The local quota counter is an estimate and must never block a
  call. Keep operation costs in `quota_cost` in sync with Google's
  published costs when adding endpoints.
- Versioning: `Cargo.toml` is the source of truth, tag is
  `v<version>`, no prereleases, Rust toolchain pinned in the
  workflows. See `context/02-releases.md` before releasing.
- Documentation is a deliverable, not decoration: any new command,
  flag, tool or error code updates `--help`, `README.md` and
  `SKILL.md` in the same commit, and the local skill copy is
  re-synced from the repo file.
- Verify before delivering: `cargo test --locked`, build the exact
  binary, and check `--help` / `--version` plus the changed command
  path. Live API checks are read-only/dry-run unless the owner
  approves a public or destructive action.
