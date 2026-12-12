# HTTP API

No route below needs authentication. CORS allows any origin.

`/admin/...` is not part of this API: it is the admin panel's web pages, behind
a login, with no CORS at all. See [admin.md](admin.md).

| Request | Returns |
| --- | --- |
| `GET /v1/metadata/<client>/<id>?lang=<lang>` | one game's metadata, images as `/cdn/` URLs |
| `GET /v1/config/index` | the launcher config files, with their SHA-256 and size |
| `GET /v1/config/files/<path>` | one config file |
| `GET /cdn/<path>` | a file from the resources dir |
| `GET /healthz` | `ok`, for health checks |
| `POST /v1/data` | **Legacy**: metadata for a set of games, images as asset indices |
| `POST /api/data` | same as `/v1/data`. **Deprecated**, kept for old launchers; will be removed |

## `GET /v1/metadata/<client>/<id>`

- `client`: `steam` or `igdb` (case-insensitive).
- `id`: the Steam app id or the IGDB game id (a number).
- `lang` (optional): a Steam language name such as `french`, `english` or
  `schinese` (letters only, case-insensitive). Default: the server's `--lang`.
  Texts missing in that language fall back to English. IGDB texts are always
  English, so `lang` is ignored for IGDB games.

```sh
curl http://localhost:3000/v1/metadata/steam/413150?lang=english
```

```json
{
  "name": "Stardew Valley",
  "short_description": "...",
  "description": "<p>...</p>",
  "tags": ["Indie", "RPG"],
  "store_pages": ["https://store.steampowered.com/app/413150"],
  "icon": "/cdn/steam/413150/icon.jpg",
  "logo": "/cdn/steam/413150/logo.png",
  "hero": "/cdn/steam/413150/library_hero.jpg",
  "cover": "/cdn/steam/413150/library_600x900.jpg",
  "header": "/cdn/steam/413150/header.jpg",
  "screenshots": ["/cdn/steam/413150/screenshot_0.jpg"],
  "movies": [
    {
      "url": "https://video.akamai.steamstatic.com/store_trailers/413150/.../hls_264_master.m3u8",
      "thumbnail": "/cdn/steam/413150/movie_thumbnail_Stardew_Valley_Trailer.jpg"
    }
  ]
}
```

Every field is always present. Single images are `null` when missing, lists
are empty. Image and movie values are URL paths relative to the server root,
already percent-encoded: prefix them with the server address. Steam trailers
are the exception: Steam only serves them as streams now, so their `url` is
the absolute URL of Steam's HLS stream (`.m3u8`), not cached by the server.
IGDB games have
no icon, logo, header or movie thumbnails (`thumbnail` is `null`); their
`movies` are YouTube trailers, only present when the server is built with the
`youtube` feature. Games cached before the server knew `header` have it `null`.

Errors answer `{"error": "<message>"}`:

| Status | When |
| --- | --- |
| `400` | unknown client, id that isn't a number, invalid `lang` |
| `404` | Steam or IGDB has no such game |
| `502` | Steam, IGDB or an image host failed or answered something unexpected |
| `500` | the cache can't be read or written |

## `GET /v1/config/index`

Lists the files of the `--config-dir` that clients may fetch, sorted by path.
See [config.md](config.md) for which files are listed and how the list
follows edits.

```sh
curl http://localhost:3000/v1/config/index
```

```json
{
  "files": [
    {
      "path": "defaults/global.toml",
      "sha256": "3dd054f521ff1f024ad16f98e697a837b5bca06d856abd007afb7b647e38f803",
      "size": 4473
    },
    {
      "path": "games/repo.toml",
      "sha256": "6aa78e958110ebd9e2cb275be40c3940f561dafebebb47076b5007d04ad4b38d",
      "size": 1588
    }
  ],
  "generation": 1
}
```

- `path`: relative to the config dir, `/`-separated. Fetch it with
  `GET /v1/config/files/<path>`.
- `sha256`: lowercase hex of the contents; also the file's `ETag`.
- `size`: in bytes.
- `generation`: starts at 1 and goes up each time a file is added, changed
  or removed. Equal generations mean equal lists (until the server restarts).

## `GET /v1/config/files/<path>`

Answers the file's bytes with:

- `ETag: "<sha256>"` and `Cache-Control: no-cache`;
- `Content-Type` from the extension: `application/toml` for `.toml`,
  `image/jpeg`, `image/png`, `image/webp`, ... for images,
  `application/octet-stream` for the rest.

Send `If-None-Match: "<sha256>"` (a list and `*` work too) to get `304 Not
Modified` with no body when the file hasn't changed.

The `ETag` is the hash of the bytes sent. Right after an edit on the server,
it can be newer than the index's `sha256` until the next rescan (2 s).

Errors answer `{"error": "<message>"}`:

| Status | When |
| --- | --- |
| `400` | the path is absolute, contains `\`, or has an empty, `.` or `..` segment (also when percent-encoded) |
| `404` | the path isn't in the current index, or the server has no `--config-dir` (`{"error": "no config dir"}`, also for `/v1/config/index`) |
| `500` | the file is listed but can't be read |

## `GET /healthz`

Answers `200` with the body `ok`. It reads no file and calls no API.

## `POST /v1/data` (legacy)

Prefer `GET /v1/metadata/...`. This route stays for launchers that haven't
moved yet.

The body maps a name of your choice to a game:

```json
{
  "stardew": { "client": "steam", "id": 413150 },
  "witcher3": { "client": "igdb", "id": 1942 }
}
```

- `client`: `steam` or `igdb` (case-insensitive).
- `id`: the Steam app id or the IGDB game id.

The answer uses the same names. A game that can't be fetched (unknown client,
API error, game not found) is logged on the server and left out of the answer,
so the request itself still succeeds. A body that isn't valid JSON of this shape
gets `422` (or `400`/`415`). Games are fetched in parallel, in the server's
`--lang`.

```json
{
  "stardew": {
    "store_pages": ["https://store.steampowered.com/app/413150"],
    "name": "Stardew Valley",
    "icon": 0,
    "logo": 1,
    "hero": 2,
    "cover": 3,
    "header": 4,
    "description": "<p>...</p>",
    "short_description": "...",
    "screenshots": [4, 5],
    "movie_streams": ["https://video.akamai.steamstatic.com/.../hls_264_master.m3u8"],
    "movies_thumbnails": [7],
    "tags": ["Indie", "RPG"],
    "assets": [
      "resources/steam/413150/icon.jpg",
      "resources/steam/413150/logo.png",
      "..."
    ]
  }
}
```

Every field but `assets` may be `null`; `header` and `movie_streams` are left
out when there is none. `movie_streams` are Steam's trailer streams (absolute
URLs, not cached), in place of `movies`; `movies_thumbnails` follow their
order. A Steam cache whose `movies` files are missing (written before trailers
were streamed) is fetched again. The other image and movie fields are
indices into `assets`. Each asset is the file's path on the server, starting
with the `--resources` dir; drop that first part and prefix `/cdn/` to fetch it
(`resources/steam/413150/logo.png` → `/cdn/steam/413150/logo.png`).

Texts come in the server's `--lang` language when Steam has it, else English.
IGDB texts are always English. IGDB games have no icon, logo or movie
thumbnails; their `movies` are YouTube trailers, only present when the server
is built with the `youtube` feature.

## Caching

Both metadata routes share one cache. The first request for a game calls
Steam or IGDB, downloads its assets and writes
`resources/<client>/<id>/data.json` (`data.<lang>.json` for a Steam game asked
in another language than `--lang`). Later requests only read that file.
Concurrent requests for the same game wait for one fetch; different games are
fetched in parallel. To refresh a game, delete its folder. An asset that fails
to download is logged and skipped; it stays listed but `/cdn/` answers `404`
for it.

## `GET /cdn/<path>`

Serves `<resources>/<path>` as a static file (`Range` and conditional requests
supported). Missing files are `404`.
