# HTTP API

No route needs authentication. CORS allows any origin.

| Request | Returns |
| --- | --- |
| `POST /v1/data` | metadata for a set of games |
| `POST /api/data` | same as `/v1/data`. **Deprecated**, kept for old launchers; will be removed |
| `GET /cdn/<path>` | a file from the resources dir |

## `POST /v1/data`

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
gets `422` (or `400`/`415`).

```json
{
  "stardew": {
    "store_pages": ["https://store.steampowered.com/app/413150"],
    "name": "Stardew Valley",
    "icon": 0,
    "logo": 1,
    "hero": 2,
    "cover": 3,
    "description": "<p>...</p>",
    "short_description": "...",
    "screenshots": [4, 5],
    "movies": [6],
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

Every field but `assets` may be `null`. The image and movie fields are
indices into `assets`. Each asset is the file's path on the server, starting
with the `--resources` dir; drop that first part and prefix `/cdn/` to fetch it
(`resources/steam/413150/logo.png` → `/cdn/steam/413150/logo.png`).

Texts come in the server's `--lang` language when Steam has it, else English.
IGDB texts are always English. IGDB games have no icon, logo or movie
thumbnails; their `movies` are YouTube trailers, only present when the server
is built with the `youtube` feature.

### Caching

The first request for a game calls Steam or IGDB, downloads its assets and
writes `resources/<client>/<id>/data.json`. Later requests only read that file.
To refresh a game, delete its folder. An asset that fails to download is logged
and skipped; it stays listed in `assets` but `/cdn/` answers `404` for it.

## `GET /cdn/<path>`

Serves `<resources>/<path>` as a static file (`Range` and conditional requests
supported). Missing files are `404`.
