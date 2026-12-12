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

## Quick start

```sh
export IGDB_ID=... IGDB_SECRET=... STEAM_KEY=...
cargo run --release -- --listen 0.0.0.0:3000 --resources ./resources --lang french
```

Then `curl localhost:3000/v1/metadata/steam/413150` returns Stardew Valley, and
`curl localhost:3000/healthz` answers `ok`.

The server speaks plain HTTP. On the internet, put it behind a TLS reverse
proxy such as Caddy.

## Settings

| Flag | Env var | Default | What |
| --- | --- | --- | --- |
| `--listen` | `STDG_SERVER_LISTEN` | `0.0.0.0:3000` | Address to listen on |
| `--resources` | `STDG_SERVER_RESOURCES` | `resources` | Cache dir, served at `/cdn/` |
| `--lang` | `STDG_SERVER_LANG` | `french` | Default Steam language of the texts (English is the fallback) |
| | `IGDB_ID`, `IGDB_SECRET` | required | Twitch app credentials for IGDB |
| | `STEAM_KEY` | required | Steam Web API key |
| | `RUST_LOG` | `info` | Log filter |

API keys are only read from the environment, never from flags. The server
refuses to start if one is missing.

## Features

- `youtube` (default): download IGDB trailers from YouTube. Build with
  `--no-default-features` to leave it out.

## Docs

- [HTTP API](docs/api.md)
- [Contributing](CONTRIBUTING.md)
- [Changelog](CHANGELOG.md)
