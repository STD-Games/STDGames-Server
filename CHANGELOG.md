# Changelog

## [Unreleased]

### Changed

- Example configs: the target and runner `native-linux` are now `linux`, as in
  the launcher.

### Removed

- The admin panel's Tokens page: gamefetch has no download tokens any more, it
  checks the players' IP addresses (`GAMEFETCH_ALLOWED_IP`).

### Fixed

- Steam trailers: Steam serves them only as HLS/DASH streams now, so the
  server cached no trailer and answered `404` for each. Trailers are now the
  absolute URL of Steam's HLS stream (`movie_streams` in `data.json`); caches
  missing their trailer files are fetched again.

### Added

- Admin panel: a Packages page (`/admin/packages`) with the packages on
  gamefetch, the configs using each, and those a config needs but nobody
  published. Protons are refused as browser uploads, which would break them.
- Admin panel at `/admin/` (cargo feature `admin`, on by default; see
  `docs/admin.md`): games grid with covers and gamefetch versions, a TOML
  editor (CodeMirror) for `games/`, `defaults/`, `emulators/` and `clients/`
  with validation, `409` on concurrent edits, and a history of the last 20
  versions with restore; build upload straight from the browser to gamefetch
  (signed 24 h tickets, 8 MiB chunks, resumable), publish from gamefetch's
  import dir, GC. Login with Argon2id accounts in
  `<admin dir>/users.toml`, in-memory sessions (`Secure`, `HttpOnly`,
  `SameSite=Strict`, 8 h idle), 5 logins a minute per IP, same-origin check on
  every change, strict CSP, audit log. Off (`404`) while there is no account.
- `stdgames-server admin add|remove|list --name` manages the panel accounts.
- Settings `--admin-dir` (`STDG_ADMIN_DIR`), `--history-dir`
  (`STDG_HISTORY_DIR`), `--gamefetch-url` (`STDG_GAMEFETCH_URL`),
  `--gamefetch-admin-key` (`STDG_GAMEFETCH_ADMIN_KEY`) and `--gamefetch-ca`
  (`STDG_GAMEFETCH_CA`). Docker: volumes `/data/admin` and
  `/data/config-history`.
- `config::ConfigStore::{write, delete, history, history_version}`: atomic
  config edits that keep the previous versions.

- `LICENSE`: the project is free software under the GNU GPL v3 (`GPL-3.0-only`).
- Docker image: multi-stage `Dockerfile` (Rust 1.100.0 builder, Debian
  trixie-slim runtime, non-root uid 10001, volumes `/data/resources` and
  `/data/config`, health check on `/healthz`) and `.dockerignore`. CI builds it
  on every push and PR, and publishes it to `ghcr.io/std-games/stdgames-server`:
  `latest` and `sha-<commit>` on every push to `master`, `vX.Y.Z` on a `v*` tag.
- `--config-dir` (`STDG_SERVER_CONFIG_DIR`): serves the launcher's configs
  (`games/`, `clients/`, `defaults/`, `emulators/`) with `GET /v1/config/index` (path,
  SHA-256 and size of each file, plus a `generation`) and
  `GET /v1/config/files/<path>` (`ETag` = SHA-256, `304` on `If-None-Match`).
  Only indexed files are served; `..`, absolute paths, `\` and empty segments
  get `400`; hidden, temp and escaping-symlink files are never listed. The dir
  is rescanned every 2 s, so edits need no restart. Without it, both routes
  answer `404`. See `docs/config.md`.
- `examples/config/`: an example config dir, whose `defaults/global.toml`
  names the game server (`[download] server`) and the sshfs storage
  (`[storage.remote]`).
- Graceful shutdown on Ctrl-C and `SIGTERM`.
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
