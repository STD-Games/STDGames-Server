# stdgames-server

The metadata server of the [STDGames launcher](https://github.com/Equoo/STDGames).
The launcher asks for the games it shows; the server fetches their names,
descriptions and images from Steam or IGDB, keeps a copy on disk, and serves
the images itself.

- **One route:** `GET /v1/metadata/steam/413150` returns a game's texts and
  the `/cdn/` URLs of its images.
- **Fetched once:** each game is cached as `resources/<client>/<id>/data.json`
  with its images next to it. Later requests never call Steam or IGDB.
- **Plain files:** the cache is a folder you can back up, inspect or delete.
- **Launcher configs:** with `--config-dir`, it also serves the game configs,
  defaults and emulator manifests the launcher syncs at startup
  (`GET /v1/config/index`), reloaded on edit with no restart.
- **Admin panel:** `/admin/` edits those configs in the browser, and uploads
  and publishes builds to gamefetch
  ([docs/admin.md](docs/admin.md)). Create an account first with
  `stdgames-server admin add --name <name>`.

## Quick start

```sh
export IGDB_ID=... IGDB_SECRET=... STEAM_KEY=...
cargo run --release -- --listen 0.0.0.0:3000 --resources ./resources --lang french \
    --config-dir examples/config
```

Then `curl localhost:3000/v1/metadata/steam/413150` returns Stardew Valley, and
`curl localhost:3000/healthz` answers `ok`. `curl localhost:3000/v1/config/index`
lists the example configs.

The server speaks plain HTTP. On the internet, put it behind a TLS reverse
proxy such as Caddy.

## Settings

| Flag | Env var | Default | What |
| --- | --- | --- | --- |
| `--listen` | `STDG_SERVER_LISTEN` | `0.0.0.0:3000` | Address to listen on |
| `--resources` | `STDG_SERVER_RESOURCES` | `resources` | Cache dir, served at `/cdn/` |
| `--lang` | `STDG_SERVER_LANG` | `french` | Default Steam language of the texts (English is the fallback) |
| `--config-dir` | `STDG_SERVER_CONFIG_DIR` | none | Launcher configs served at `/v1/config/` ([details](docs/config.md)); unset = those routes answer 404 |
| `--admin-dir` | `STDG_ADMIN_DIR` | `admin` | Admin panel accounts ([details](docs/admin.md)); the panel is off while there is none |
| `--history-dir` | `STDG_HISTORY_DIR` | `config-history` next to the config dir | Previous versions of configs edited in the panel |
| `--gamefetch-url` | `STDG_GAMEFETCH_URL` | none | gamefetch's base URL, for the panel's Builds pages |
| `--gamefetch-admin-key` | `STDG_GAMEFETCH_ADMIN_KEY` | none | gamefetch's admin key; never logged |
| `--gamefetch-ca` | `STDG_GAMEFETCH_CA` | none | Extra PEM CA to trust for gamefetch |
| | `IGDB_ID`, `IGDB_SECRET` | required | Twitch app credentials for IGDB |
| | `STEAM_KEY` | required | Steam Web API key |
| | `RUST_LOG` | `info` | Log filter |

API keys are only read from the environment, never from flags. The server
refuses to start if one is missing.

## Docker

```sh
docker build -t stdgames-server .
docker run -d -p 127.0.0.1:3000:3000 \
  -e IGDB_ID=... -e IGDB_SECRET=... -e STEAM_KEY=... \
  -v stdg-resources:/data/resources stdgames-server
```

CI publishes the image to `ghcr.io/std-games/stdgames-server`: `latest` and
`sha-<commit>` on every push to `master`, `vX.Y.Z` on a `v*` tag. For a real
install with HTTPS, use the `deploy/` bundle of the workspace (Caddy in front,
nothing else published).

The image runs as user `stdg` (uid 10001) and sets these defaults:

| Env var | Image default | What |
| --- | --- | --- |
| `STDG_SERVER_LISTEN` | `0.0.0.0:3000` | Address to listen on |
| `STDG_SERVER_RESOURCES` | `/data/resources` | CDN cache, a volume |
| `STDG_SERVER_CONFIG_DIR` | `/data/config` | Launcher configs served at `/v1/config/`, a volume |
| `STDG_ADMIN_DIR` | `/data/admin` | Admin accounts, a volume |
| `STDG_HISTORY_DIR` | `/data/config-history` | Config history of the panel, a volume |

The API keys are never in the image: pass them with `-e` or an env file.
The health check calls `GET /healthz` with busybox `wget`.

## Features

- `youtube` (default): download IGDB trailers from YouTube.
- `admin` (default): the admin panel and the `admin` subcommand.

Build with `--no-default-features` to leave them out (add back one with
`--features youtube` or `--features admin`).

## Docs

- [HTTP API](docs/api.md)
- [Serving launcher configs](docs/config.md)
- [Admin panel](docs/admin.md)
- [Contributing](CONTRIBUTING.md)
- [Changelog](CHANGELOG.md)

## License

GPL-3.0-only. See [LICENSE](LICENSE).
