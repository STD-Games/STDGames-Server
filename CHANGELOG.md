# Changelog

## [Unreleased]

### Added

- Docker image: multi-stage `Dockerfile` (Rust 1.100.0 builder, Debian
  trixie-slim runtime, non-root uid 10001, volumes `/data/resources` and
  `/data/config`, health check on `/healthz`) and `.dockerignore`. CI builds it
  on every push and PR and pushes `v*` tags to `ghcr.io/std-games/stdgames-server`.
- `POST /v1/data`, the versioned path of the metadata route.
- Settings through flags with env fallbacks: `--listen` (`STDG_SERVER_LISTEN`),
  `--resources` (`STDG_SERVER_RESOURCES`) and `--lang` (`STDG_SERVER_LANG`).
  Defaults keep the old behaviour (`0.0.0.0:3000`, `resources`, `french`).
- Timeouts on Steam and IGDB calls (15 s) and on asset downloads (10 s to
  connect, 30 s between reads).
- `youtube` feature (default on) for IGDB trailer downloads. `rusty_ytdl` fails
  `cargo deny` (RUSTSEC-2025-0003 in `fast-float`, no fix; MPL-2.0 crates), so
  it can now be left out with `--no-default-features`; the advisory and licences
  are allowed for it only, in `deny.toml`.
- Tests for the Steam and IGDB mapping (JSON fixtures in `tests/fixtures/`) and
  for the router, with no network.
- Toolchain pin (1.100.0), `rustfmt.toml`, `clippy.toml`, `deny.toml`, lints,
  CI, `README.md`, `docs/api.md`, `CONTRIBUTING.md`, this changelog.

### Changed

- The binary is now `stdgames-server` (was `server`).
- A missing `IGDB_ID`, `IGDB_SECRET` or `STEAM_KEY` stops the server at startup
  with an error naming every missing variable, instead of a panic.
- IGDB logs in on the first IGDB request, not at startup.
- Logs default to `info` and follow `RUST_LOG` (were always `debug`).
- HTTPS uses rustls instead of OpenSSL.
- The `client` of a request is checked first: an unknown client is skipped
  without touching the disk, and the cache dir name is always lowercase
  (`Steam` and `steam` share `resources/steam/`).
- IGDB games without a summary no longer fail.
- Failures are logged as warnings with their cause, instead of being dropped.
- `src/main.rs` only parses settings and serves; the logic is in `src/lib.rs`.

### Deprecated

- `POST /api/data`: use `POST /v1/data`. The old path will be removed once the
  launcher has moved.
