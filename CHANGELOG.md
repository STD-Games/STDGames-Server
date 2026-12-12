# Changelog

## [Unreleased]

### Added

- `GET /v1/metadata/<client>/<id>?lang=<lang>`: one game, with images and
  movies as `/cdn/` URLs. JSON errors: `400` for a bad client, id or lang,
  `404` for a game Steam or IGDB doesn't know, `502` for upstream failures.
  A Steam game asked in another language than `--lang` is cached as
  `data.<lang>.json`.
- `GET /healthz`, answering `ok`, for container health checks.
- Steam games also download `header.jpg` (`header` in both routes; left out of
  `POST /v1/data` answers when absent, so old caches answer the same).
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

- Requests no longer wait for each other: a lock per game replaces the global
  lock held across network calls, so different games are fetched in parallel
  (also within one `POST /v1/data`) and concurrent requests for the same game
  fetch it once. `data.json` is written through a rename, never half-written.
- An expired IGDB token is renewed once when IGDB answers `401`, instead of
  failing every IGDB request until a restart.
- `--lang` must be letters only; anything else stops the server at startup.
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

- `POST /api/data`: use `GET /v1/metadata/...`. The old path will be removed
  once the launcher has moved.
- `POST /v1/data` is legacy: new launchers use `GET /v1/metadata/...`.
