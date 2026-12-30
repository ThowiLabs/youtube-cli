# Releases and versioning

## Version control

- `Cargo.toml` `version` is the single source of truth for the
  release version. The git tag is always `v<version>`.
- The Rust compiler is pinned in the workflows (`RUST_VERSION` in
  `.github/workflows/build.yml` and `ci.yml`) so every release is
  built with a known toolchain. Bump it deliberately, in its own
  commit, when upgrading the compiler.
- No prereleases.

## Cutting a release

1. Bump `version` in `Cargo.toml` (and refresh `Cargo.lock` with a
   local `cargo build`), commit, push to `main`. CI must be green.
2. Either run the Release workflow manually with that version, or
   push the matching tag:

   ```sh
   git tag v0.1.0
   git push origin v0.1.0
   ```

3. The workflow validates version == Cargo.toml, builds the four
   binaries, creates the tag (manual dispatch) and publishes the
   GitHub Release with generated notes.

A version that already has a release cannot be released again; bump
the version instead.

## Assets

| Asset | Platform |
| --- | --- |
| `youtube-cli-<version>-linux-amd64` | Linux x86-64, static musl |
| `youtube-cli-<version>-linux-arm64` | Linux ARM64, static musl |
| `youtube-cli-<version>-windows-amd64.exe` | Windows x86-64, MinGW, system DLLs only |
| `youtube-cli-<version>-windows-arm64.exe` | Windows ARM64, LLVM-MinGW, system DLLs only |
| `SHA256SUMS` | SHA256 of every binary |

Verify a download with `sha256sum -c SHA256SUMS` (Linux) or
`Get-FileHash` (Windows). The same matrix build runs in CI on every
push to `main`, so release binaries are built exactly like the ones
CI validated.
