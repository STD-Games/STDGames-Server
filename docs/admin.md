# Admin panel

`https://SERVER_DOMAIN/admin/` is a small web panel to:

- see the games (`games/*.toml`) with their covers, and edit their config as
  TOML, with a history and a restore button;
- edit the other launcher configs (`defaults/`, `emulators/`, `clients/`);
- upload a game build from the browser straight to gamefetch, publish it,
  and drop old versions;
- manage the packages games share (Proton, a Steam API emulator).

It is built in by default (cargo feature `admin`). It needs `--config-dir`,
and it stays off (every `/admin` URL answers `404`) until an admin account
exists.

## Setup

1. Give the server a config dir (`STDG_SERVER_CONFIG_DIR`) and an admin dir
   (`STDG_ADMIN_DIR`, `/data/admin` in Docker). Keep both on volumes.
2. Create the first account. The password is asked twice on the terminal
   (at least 12 characters):

   ```sh
   docker compose exec server stdgames-server admin add --name alice
   # without Docker:
   stdgames-server admin add --name alice --admin-dir ./admin
   ```

   Scripts can pipe it instead: `printf '%s\n' "$PW" | stdgames-server admin add --name alice --password-stdin`.
   `admin list` shows the accounts, `admin remove --name alice` removes one.
   Changes apply to a running server at once: no restart.
3. Open `https://SERVER_DOMAIN/admin/` and log in.

For the Builds and Packages pages, also set the gamefetch settings below, with
the same admin key as gamefetch's `GAMEFETCH_ADMIN_KEY` (`gamefetch admin-key`
prints a fresh one). Without them, those pages are hidden. gamefetch must set
`GAMEFETCH_ADMIN_ORIGIN=https://SERVER_DOMAIN` so browsers may upload to it.

## Settings

| Flag | Env var | Default | What |
| --- | --- | --- | --- |
| `--admin-dir` | `STDG_ADMIN_DIR` | `admin` (`/data/admin` in Docker) | Holds `users.toml`, the accounts |
| `--history-dir` | `STDG_HISTORY_DIR` | `config-history` next to the config dir | Previous versions of edited configs, the last 20 of each |
| `--gamefetch-url` | `STDG_GAMEFETCH_URL` | none | gamefetch's base URL, e.g. `https://dl.example.org`. `https://` only; `http://` is accepted for loopback hosts |
| `--gamefetch-admin-key` | `STDG_GAMEFETCH_ADMIN_KEY` | none | gamefetch's admin key (32+ chars). Use the env var: flags show up in `ps` |
| `--gamefetch-ca` | `STDG_GAMEFETCH_CA` | none | Extra PEM CA to trust for gamefetch (a games host with Caddy `tls internal`) |

## Pages

- **Games** (`/admin/`): one card per `games/*.toml`. The cover comes from the
  config's own `[metadata] cover`, else from the server's metadata cache
  (keyed on `app_id`, else `[metadata] igdb_id`); an uncached cover is
  fetched in the background (at most 10 s). With gamefetch, each card shows
  the latest published version and its size. "New game" creates
  `games/<id>.toml` from a template.
- **Editor** (`/admin/games/<id>`, `/admin/edit?path=...`): a CodeMirror TOML
  editor (a plain textarea without JavaScript).
  - Save parses the text first: invalid TOML is shown back with its line and
    column, and the file is left alone.
  - The page carries the file's SHA-256: if someone changed the file since,
    the save answers `409` and keeps your text so you can copy it.
  - Each save, restore or delete first copies the current file to the history
    dir (`<history>/<path>/<unix ms>.toml`, last 20 kept). Restore puts a
    version back; delete needs a confirmation box.
  - Files are written through a temp file and a rename. The config rescan
    publishes the change to launchers within 2 s.
- **Configs** (`/admin/configs`): the `*.toml` files of `defaults/`,
  `emulators/` and `clients/`, with the same editor, and "New file".
- **Builds** (`/admin/games/<id>/builds`):
  - the published versions;
  - **Upload**: pick a folder and a version label. The server signs an
    upload ticket (24 h, one upload), then `upload.js` sends the files
    straight to gamefetch in 8 MiB chunks and finishes the upload into
    `<import>/<game>-<version>`. The game bytes never go through this server.
    If the tab closes or the network drops, pick the same folder and version
    again: it resumes where it stopped (the ticket is kept in the tab's
    `sessionStorage`);
  - **Publish**: pick a folder of gamefetch's import dir (uploaded, or copied
    there with rsync) and a version. The job's state refreshes every 2 s;
  - **Old versions**: GC, keeping the last N versions of every game;
  - delete an import folder.
- **Packages** (`/admin/packages`): what is on gamefetch besides games, and
  every package a config names (`${package.NAME}`, or `[download] preload`),
  with its latest version and the configs using it.
  - One that a config needs but is not published shows in red. A name with
    `${game.id}` is looked up for each game that has the mode and does not set
    that layer param itself. Names using other variables are not checked.
  - "New package" opens the Builds page of a new name. It is listed once
    published, or once a config names it. Don't make it a game: launchers
    would list it.
  - `proton` and `proton-*` can't be uploaded from the browser, which drops
    symlinks and executable bits: copy the folder into the import dir with
    `rsync -a` (the Builds page shows the command), then publish it there.

## Security model

- **Accounts**: `users.toml` holds Argon2id hashes (`password-auth`), mode
  `0600`. There is no default account. Removing an account or changing its
  password ends its sessions.
- **Sessions**: kept in memory, so a restart logs everyone out. The cookie
  `stdg_admin` is `Secure; HttpOnly; SameSite=Strict; Path=/admin` and
  expires after 8 hours without a request. The session id changes at login.
  Since the cookie is `Secure`, browsers only send it over HTTPS (or to
  `localhost`): serve the panel behind TLS.
- **Login rate limit**: 5 `POST /admin/login` per minute per client IP, then
  `429`. The client IP is the first `X-Forwarded-For` address, else the TCP
  peer. That header is trusted because only Caddy reaches the server, and
  Caddy replaces any `X-Forwarded-For` a client sends with the real address.
  If something else can reach port 3000, firewall it.
- **CSRF**: on top of `SameSite=Strict`, every request but `GET`/`HEAD` must
  have an `Origin` (or `Referer`) whose host equals the `Host` header; Caddy
  passes `Host` through. Anything else gets `403`.
- **Headers** on every `/admin` answer:
  `Content-Security-Policy: default-src 'self'; connect-src 'self' <gamefetch origin>; img-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'`,
  `X-Content-Type-Options: nosniff`, `Referrer-Policy: same-origin`,
  `X-Frame-Options: DENY`, and `Cache-Control: no-store` (assets aside).
  The pages have no inline script or style. The public routes' open CORS
  never applies to `/admin`.
- **Assets**: htmx 2.0.11 and CodeMirror 5.65.21 are vendored in
  `src/admin/assets/` and embedded in the binary; nothing is loaded from
  another site.
- **gamefetch**: the server calls its admin API with
  `Authorization: Bearer <admin key>`, over HTTPS only (or loopback HTTP),
  without following redirects. The key never reaches a browser and is never
  logged. Browsers get only a ticket: `HMAC-SHA256(key, upload|game|version|expiry)`
  for one upload id, valid 24 h (see `ADMIN-CONTRACT.md` in the workspace).
- **Paths**: only `*.toml` files under `games/`, `clients/`, `defaults/` and
  `emulators/` can be edited; hidden and temp names, `..`, absolute paths
  and symlinks are refused.
- **Audit log**: every change is logged at `info` as
  `admin=<name> action=<login|save|create|delete|restore|upload|publish|gc|delete-import> target=<path or id>`.
- **Optional**: restrict `/admin*` to some IPs in Caddy (`remote_ip`
  matcher), see the `deploy/` bundle.
