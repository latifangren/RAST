# App packages

An `app` package is a desktop app that App Center installs from the official
catalog: a window, and optionally a server program RAST runs next to itself.
RAST AI is the first (package `ai-agent`, app id `agent`), so it updates
through App Center instead of RAST releases.

## Manifest

A package manifest (`docs/rast-package.schema.json`) with `"type": "app"` and
an `app` section; the `runtime` section is optional:

```json
"app": {
  "id": "agent",
  "window": {
    "entry": "ui/app.js",
    "styles": ["ui/app.css"],
    "sdk": 1,
    "singleton": true,
    "defaultSize": {"w": 1080, "h": 720}
  },
  "server": {
    "executable": "bin/rast-ai-agent",
    "hostApi": 1,
    "apiPrefix": "/api/ai",
    "eventPrefix": "ai."
  }
}
```

- `id`: the desktop app id. A package app with a built-in app's id takes its
  place (its window, its `/api/<segment>`, its access rules).
- `window.opens` (optional): files the window opens, offered in File
  Station's menu, preview and details as "Open in <app>": a kind (`text`,
  `image`, `pdf`, as File Station recognizes them) or an extension with its
  dot (`.py`), at most 64. The app opens with the parameters `{ path }`; a
  file without a preview opens in the first such app on a double-click.
- Access: an app with only a window may be opened by every account unless a
  group or account rule says otherwise (it does only what the person could
  do through RAST's API); an app with a server program needs an
  administrator's grant. Both are listed in the access rules.
- A web page window: `window.entry` names an `.html` page (e.g.
  `web/index.html`, with `sdk: 1` and no `styles`), a self-contained web
  app such as the Craft apps' WebAssembly builds. The desktop shows it in a
  frame sandboxed without `allow-same-origin`, so it runs in an opaque
  origin: no session, no RAST API, no browser storage of its own, and it
  may reach the web.
  RAST serves the page's folder at `/api/appweb/<key>/…` (`key` = HMAC of
  app id, version, revision and the bridge's generation with the server's
  secret, given only with `/api/appfiles`) without a sign-in, with `.wasm`
  as `application/wasm`, `Access-Control-Allow-Origin: *` and the policy
  `WEB_CSP` in `src/apphost/proxy.rs` (inline scripts and
  `'wasm-unsafe-eval'` allowed in the sandbox).
- The page itself comes with RAST's bridge script
  (`src/apphost/web_bridge.js`, uncached): for an app that follows
  ArtCraft's Craft web host contract (craft-web-host, craft-web-api) it
  turns on the same-document host mode (`data-host="page"` on the page's
  canvas) and relays between the app and its window with `postMessage`.
  The window opens `{ path }` in the app, stores its saves (Save writes the
  open file; Save As and exports ask for a folder), and answers other apps'
  requests (`ctx.desktop.request`) through the app's page command API.
  The page opens as `<page>?control`, the contract's opt-in for that API
  (PdfCraft and FigCraft put `window.<app>` on the page only then; a page
  that knows no such flag ignores it).
  Such a window may name the files it opens in `opens` (RAST 0.9.20 and
  later). Any web page app may follow the contract (RAST 0.9.21 and
  later): an element with an `id` and `data-rast-app` (the app's name,
  e.g. `<main id="notes" data-rast-app="notes">`) stands for the Craft
  canvas; the app listens for `<name>:open` (`detail: {name, bytes}`) and
  `<name>:saved` on it, dispatches `<name>:ready`, `<name>:save`
  (`{name, bytes, id, saveAs}`), `<name>:dirty` and `<name>:failed` on it,
  and answers requests with `window.<name>.request(method, params)` (a
  promise).
- Storage for web pages (RAST 0.9.21 and later): RAST's storage script
  (`src/apphost/web_storage.js`, before the bridge) gives the page
  `localStorage` and `indexedDB`, which the window keeps for the account on
  the server (`/api/webstorage/<appId>`, table `web_storage`): an app's
  settings and what it keeps follow the account to every browser, and each
  account has its own. The frame's name carries the account's
  `localStorage` of the app into the page before its modules run (5 MB at
  most); IndexedDB covers databases with versions, object stores with or
  without a key path and key generator, `put`, `add`, `get`, `getKey`,
  `getAll`, `getAllKeys`, `count`, `delete` and `clear` by key or key
  range, and transactions that commit or abort whole (indexes and cursors
  throw `NotSupportedError`). One app keeps at most 256 MB for an account.
- `window.entry`: an ES module whose default export is `{ mount(ctx, sdk) }`;
  RAST serves the entry's folder at
  `/api/appfiles/<appId>/<version>/<revision>/…` (immutable per version).
- `server.apiPrefix`: `/api/<segment>`, a segment RAST does not use itself
  (`HOST_API_SEGMENTS` in `src/packages/manifest.rs`).
- `server.eventPrefix`: the only live event kinds and audit actions the app
  may publish.

## The server program

RAST starts the default version's `executable` as its own user, with a
cleared environment and restarts (1 s up to 60 s apart) when it stops:

| Variable | Meaning |
| --- | --- |
| `RAST_APP_SOCKET` | where the app listens (HTTP/1.1 over a Unix socket) |
| `RAST_HOST_SOCKET` | RAST's host API |
| `RAST_APP_TOKEN` | this start's secret: RAST sends it as `X-Rast-Token`, the app as `Authorization: Bearer` |
| `RAST_APP_DATA` | the app's own folder (0700), kept across updates |
| `RAST_APP_ID`, `RAST_APP_VERSION`, `RAST_VERSION`, `RAST_HOST_API` | what runs |
| `RAST_<NAME>_CLIENT_ID`, `RAST_<NAME>_CLIENT_SECRET` | passed on from RAST's own environment when set there (e.g. `/etc/rast/rast.env`): OAuth clients for the app's sign-ins, such as RAST AI's `RAST_ANTIGRAVITY_CLIENT_*`, `RAST_GEMINI_CLI_CLIENT_*` and `RAST_IFLOW_CLIENT_*`. Nothing else of RAST's environment reaches the app; restart `rast.service` after changing them |

Requests below `apiPrefix` reach the app after RAST's sign-in, CSRF and access
checks, without cookies or `Authorization`, with `X-Rast-Token`,
`X-Rast-User` (JSON `{id, username, displayName, role, admin}`) and
`X-Rast-Client-Ip`. Cookies the app sets stay out of the browser.

## Host API v1

Over `host.sock`, each request with the app's token. The routes and their
answers are listed in `src/apphost/host_api.rs`: info (RAST's version, the
app's folders, RAST's private paths), accounts, groups, an account's app
access, live events (`{events:[…]}` keeps their order), audit entries, File
Station operations as an account (list, read, search, write, mkdir; File
Station's checks, quota and live updates), commands (as root through the
Terminal helper, or in an account's sandbox), and RAST AI's one-time data
handover (`src/apphost/migrate.rs`). A version's routes never change meaning;
new routes come with later versions.

`hostApi` 2 (in `/v1/info`) adds what a window of a web page app on the
server needs (RAST AI's app windows, which keep working in WordCraft when
the person closes RAST): RAST's own address on the server (`localUrl`), a
web page app's page for an account that may open it (`web` in
`/v1/users/{id}/apps/{appId}`; RAST serves its files by the key in that
path alone), an account's files as bytes (`POST /v1/files/bytes` to read,
`PUT /v1/files/bytes?userId=&path=` to write, at most 64 MiB), and an
account's storage of a web page app (`/v1/users/{id}/webstorage/{appId}/…`,
the same as the account's own `/api/webstorage/{appId}/…`).

`hostApi` 3 adds windows of RAST's own window code on the server (RAST AI
works in File Station and the other apps there; `hostApi` 8 limits which):
a session of an account for such a window (`POST /v1/users/{id}/window-sessions`, 12
hours at most, shown in the account's Sessions as "RAST app window on the
server" and in the audit log as `auth.window_session`; `DELETE
/v1/users/{id}/window-sessions/{sessionId}` ends it), and each app's
`window` kind in `/v1/users/{id}/apps`. Signed in with that session at
`localUrl`, `/?window=<appId>` shows that app's window alone, maximized,
with neither the taskbar nor the account's saved windows (nothing of the
desktop is saved from it); the page's `window.__rastWindow` opens it with
parameters (`open`), sends it requests (`request`, `answers`) and tells
its state and text (`state`, `text`). RAST takes changes from its own
address on the server as from its public address.

`hostApi` 4 keeps commands' answers while RAST restarts: a command sent to
`/v1/terminal/run` or `/v1/sandbox/run` with a `runId` (1-64 letters,
digits, `-` and `_`, unique per account) runs to its end in the terminal
helper even when RAST stops meanwhile, and its answer waits there for an
hour: `POST /v1/terminal/run-result` (or `/v1/sandbox/run-result`) with
`{userId, runId, waitSecs}` answers `{state: "done", …}` with the command's
output, `{state: "running"}`, or 409 `refused` with `detail` `unknown_run`.
RAST AI takes its replies up this way after RAST restarts (a deploy run
from RAST AI included). The root helper keeps answers once it runs this
RAST (`sudo systemctl restart rast-terminal` after updating; open Terminal
shells end then); a helper from before answers as it did, without keeping.

`hostApi` 5 adds notifications (`POST /v1/notifications`: a notification
in the Notification Center of one account, some, the administrators or
everyone).

`hostApi` 6 gives a command on `/v1/terminal/run` environment variables
(`env`: `{NAME: value}`, at most 32 names of letters, digits and `_`, 16 KiB
in all) besides its login shell's own, kept out of the command's text,
which `ps` shows every account on the server. RAST AI gives an
administrator's commands their own GitHub sign-in this way (`GH_TOKEN` and
git's credentials). As with `hostApi` 4, the root helper takes them once it
runs this RAST (`sudo systemctl restart rast-terminal`); a helper from
before runs the command without them and answers `envDropped: true`.
Sandbox commands take none (400).

`hostApi` 7 tells each group's shared workspace (`workspace` in `GET
/v1/groups`: its folder, like `/shared/DEVELOPER`, or null). An
administrator turns it on in Control Panel → Groups: the group gets a
shared folder every member reads and writes, first in their File Station.
RAST AI gives such a group a space of its own whose chats every member
shares.

`hostApi` 8 binds and scopes the window sessions of `hostApi` 3. The
request names the window's app (`{"app": "files"}`; 400 without it): File
Station, Mail, Resource Monitor or Activity Logs, which the account may
open now. Control Panel, Terminal, Sandbox Studio, Backup, App Center and
Docker never get one (403). The account must first allow the calling app
to open that app's windows, from its own signed-in session with its
password (and its 2FA code when 2FA is on): Control Panel → Profile → Apps
that open windows as you; until then the answer is 403 with code
`consent_required`. Consent for one app opens no other app. The session
reaches only that app's routes, plus `GET /api/auth/me`, `/api/events`
(that app's events only), `/api/appearance` and `/api/appfiles`; every
other route answers 403. It lasts 12 hours from its start and is never
extended; withdrawing the consent, a change of the account's role, its
access to the app or the calling app ends it at once. Window sessions
opened before `hostApi` 8 end with the upgrade.

## Window SDK v1

Before importing the window module, the desktop sets
`globalThis.__RAST_SDK__` to RAST's own `api`, `components`, `dom`,
`format`, `icons`, `realtime` and `ui` modules (`frontend/src/core/sdk.ts`).
`frontend/src/core/sdk-v1.json` pins what each exports; a test fails when
one disappears.

`frontend/scripts/build-app.mjs <entry.ts> <out dir>` bundles a window
(`app.js` + `app.css`), pointing imports of those core modules at the SDK.

## RAST AI

RAST AI's source lives in the package repository
(<https://github.com/Enricko/rast-packages/tree/main/apps/ai-agent>): a Rust
crate built against a pinned RAST commit (RAST's library gives it accounts,
the audit log, the sandbox and the host API) and a window built with
`frontend/scripts/build-app.mjs` from a RAST checkout. Its workflow there
releases `ai-agent-v<version>`; the catalog takes RAST AI's versions from
`packages.ai-agent.releaseRepos` (newest home first). RAST hands `/api/ai/*`
to the package's server while it runs; on its first start the package takes
RAST AI data an older RAST kept (`apphost::migrate`).
