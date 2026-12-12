# stdgames-server

The metadata server of the [STDGames launcher](https://github.com/Equoo/STDGames).
The launcher asks for the games it shows; the server fetches their names,
descriptions and images from Steam or IGDB, keeps a copy on disk, and serves
the images itself.

- **Fetched once:** each game is cached as `resources/<client>/<id>/data.json`
  with its images next to it. Later requests never call Steam or IGDB.
- **Plain files:** the cache is a folder you can back up, inspect or delete.

## Quick start

```sh
export IGDB_ID=... IGDB_SECRET=... STEAM_KEY=...
cargo run --release -- --listen 0.0.0.0:3000 --resources ./resources --lang french
```

The server speaks plain HTTP. On the internet, put it behind a TLS reverse
proxy such as Caddy.

## Settings

| Flag | Env var | Default | What |
| --- | --- | --- | --- |
| `--listen` | `STDG_SERVER_LISTEN` | `0.0.0.0:3000` | Address to listen on |
| `--resources` | `STDG_SERVER_RESOURCES` | `resources` | Cache dir, served at `/cdn/` |
| `--lang` | `STDG_SERVER_LANG` | `french` | Steam language of the texts (English is the fallback) |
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

Tagged releases are also on `ghcr.io/std-games/stdgames-server` (`vX.Y.Z` and
`latest`). For a real install with HTTPS, use the `deploy/` bundle of the
workspace (Caddy in front, nothing else published).

The image runs as user `stdg` (uid 10001) and sets these defaults:

| Env var | Image default | What |
| --- | --- | --- |
| `STDG_SERVER_LISTEN` | `0.0.0.0:3000` | Address to listen on |
| `STDG_SERVER_RESOURCES` | `/data/resources` | CDN cache, a volume |
| `STDG_SERVER_CONFIG_DIR` | `/data/config` | Launcher configs, a volume (read once config serving lands) |

The API keys are never in the image: pass them with `-e` or an env file.
The health check calls `GET /healthz` with busybox `wget`.

## Features

- `youtube` (default): download IGDB trailers from YouTube. Build with
  `--no-default-features` to leave it out.

## Docs

- [HTTP API](docs/api.md)
- [Contributing](CONTRIBUTING.md)
- [Changelog](CHANGELOG.md)
