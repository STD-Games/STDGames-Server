# Serving launcher configs

With `--config-dir <DIR>` (env `STDG_SERVER_CONFIG_DIR`), the server hands
the launcher its configs: game configs, global defaults, runner defaults and
emulator manifests. Clients only need the server's address; everything else,
including where games are downloaded from, comes from these files.

Without `--config-dir`, the server runs as before and the config routes
answer `404 {"error": "no config dir"}`. With it, a missing dir (or a file
in its place) stops the server at startup; an empty dir is fine.

## Layout

The dir has the same layout as the launcher's working dir:

```
config/
├── defaults/
│   ├── global.toml          # [download] server, [storage.remote] sshfs, ...
│   └── runners/
│       ├── native-linux.toml
│       └── windows.toml
├── clients/
│   └── mgba.toml            # Steam, Epic, emulator clients
├── emulators/
│   └── mgba.toml
└── games/
    ├── repo.toml
    ├── art/repo-cover.jpg   # [metadata] cover = "art/repo-cover.jpg"
    └── settings/repo/rx6500/SettingsData.es3   # [[settings]] files
```

[`examples/config/`](../examples/config) is a working example: the launcher's
defaults, two games, the clients and one emulator. Its `defaults/global.toml` sets
`[download] server = "https://games.example.org/fetch"` and a
`[storage.remote]` sshfs block for `games.example.org`, port 2222, user `std`;
replace them with your own hosts.

## Which files are served

| Dir | Files |
| --- | --- |
| `games/` | every file, in any subdir. Game configs name other files relative to their own dir: `[metadata]` images, `[[settings]]` preset files of any type |
| `clients/` | every file, in any subdir: client configs (Steam, Epic, emulators) and the files they name |
| `defaults/` | `*.toml`, in any subdir |
| `emulators/` | `*.toml`, in any subdir (the launcher reads `emulators/*.toml`) |

Anything else is never listed, and so never served:

- files outside these four dirs (notes at the root, ...);
- hidden files and dirs (`.git/`, `.repo.toml`);
- editor and download leftovers: `name~`, `#name#`, `*.swp`, `*.swo`,
  `*.swx`, `*.tmp`, `*.temp`, `*.part`, `*.partial`, `*.crdownload`;
- symlinks that point outside the config dir, and dangling ones. Symlinks
  inside it are followed; a dir reached twice (a loop, or two links to it)
  is listed once;
- names that aren't valid UTF-8 (logged).

A file is only served when its path is in the current index, so a request
can never reach a file outside the dir. Paths with `..`, `.`, empty
segments, `\` or a leading `/` are refused with `400` before that.

## Live reload

The server rescans the dir every 2 seconds. Editing, adding or removing a
file needs no restart: the change shows up in `GET /v1/config/index` within
2 seconds, and `generation` goes up by one.

- Only files whose size or modification time changed are hashed again; the
  rest keep their hash.
- The new index replaces the old one in one step: a request sees either the
  old list or the new one, never a mix.
- If a rescan fails (the dir was removed, a permission error), the error is
  logged as a warning and the previous index stays.
- Write files in one go (save to a temp name, then rename) so a rescan never
  lists a half-written file. Temp names like `*.tmp` and `*.part` are skipped.

## How the launcher uses it

The launcher (Phase 3 of the plan, `crates/stdg-launcher/src/server.rs`) finds
the server from `$STDG_SERVER`, else the address built into it
(`STDG_SERVER_URL` at build time). At startup it:

1. fetches `GET /v1/config/index`;
2. downloads each file whose `sha256` differs from its cached copy into
   `<data home>/stdgames/server-cache/config/`, and deletes the cached files
   the server no longer lists;
3. on any failure, warns and keeps the cache (offline mode).

Then every config is looked up in this order, the first match winning:

1. **local override**: the working dir (`games/repo.toml` next to the
   launcher wins over the server's);
2. **server cache**: the files synced from this server;
3. **bundle**: `$STDG_CONFIG_DIR`, the configs shipped with the launcher,
   for the first run and offline use.

So the launcher repo's `defaults/global.toml` is a dev and example copy; the
real one lives in the server's config dir.
