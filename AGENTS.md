# AGENTS.md

Guidance for AI agents and contributors working on this repo.

- Read `SKILL.md` for how the tool is used, `README.md` for user
  documentation, and `context/` for project decisions
  (`01-initial-context.md`, `02-releases.md`).
- The standalone CLI is the product. The ThowiShell plugin is an
  internal consumer; never couple the CLI to ThowiShell.
- Code, comments, docs and commit messages in English.
- Keep dependencies minimal: no SDK, no clap. `ureq` + `rustls`
  (ring), `serde_json`, `sha2`, `getrandom` are the current set;
  justify any addition.
- Safety invariants: uploads default to private, destructive
  commands dry-run without `--yes`, secrets and tokens never in
  git or logs, config files mode 600 on Unix.
- The `--json` envelope (`ok`/`command`/`data`/`error`/`meta`),
  stable error codes, and exit codes (0 ok, 1 error, 2 usage) are
  a public contract for scripts and the ThowiShell plugin; do not
  break them silently. Breaking changes bump the minor version.
- Versioning: `Cargo.toml` is the source of truth, tag is
  `v<version>`, no prereleases, Rust toolchain pinned in the
  workflows. See `context/02-releases.md` before releasing.
- Verify before delivering: `cargo test --locked`, build the exact
  binary, and check `--help` / `--version` plus the changed command
  path. Live API checks only with the owner's approval for anything
  public or destructive.
