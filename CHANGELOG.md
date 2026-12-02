# Changelog

All notable changes to RAST are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Release notes published on GitHub are generated from the matching section of
this file by `scripts/changelog-section.sh`.

## [Unreleased]

### Added

- Admin-only host storage (Tahap 0–2 of the host-storage proposal, see
  `docs/HOST_STORAGE.md`): a read-only inventory of host disks, filesystems
  and mounts (`GET /api/admin/storage/inventory`), a Storage Manager desktop
  app, and a Host Files desktop app for browsing host roots. Registered
  read-write roots support upload, mkdir, rename, copy, move and delete
  (audited); the server stays unprivileged and every host path is resolved
  through a symlink-refusing resolver with a mount-identity check, so a
  missing disk fails closed instead of writing into its mount directory.
- Admin-only mount/unmount of existing filesystems (Tahap 3): the
  `rast-storage-helper.service` root helper (`sudo rast storage enable`)
  mounts allowlisted filesystems by UUID at `/mnt/<name>` with data-safe
  options (read-only by default, always `noexec`/`nosuid`/`nodev`) and
  verifies the mount table before answering; mounts run as jobs in the
  `storage_operations` journal (`queued → preflight → applying → verified
  → succeeded/failed`, idempotent while live, audited), with reboot
  reconciliation for desired mounts and automatic Host Files roots for
  mounted volumes.
- Admin-only format, partition-create and partition-delete (Tahap 4):
  destructive operations are created in `awaiting_confirmation` with a
  preview, a one-shot confirmation token (only its hash is stored) and a
  step-up (TOTP code when the admin has 2FA, else the admin password),
  expiring after 15 minutes and locking after 5 failed attempts; the
  helper re-verifies the target identity from the disk itself and runs
  `mkfs` / `sfdisk` with fixed argv, refusing mounted targets, the
  system disk, managed mounts and Host Files roots. Pool creation stays
  out of scope (proposal §14.3).
- Admin-only CasaOS coexistence report and Compose import preview
  (Tahap 5, step 1 — read-only): `GET /api/admin/storage/casaos`
  reports CasaOS detection, the AppData inventory, mount ownership
  (casaos / rast / system / unknown) and host-port conflicts, and a
  new CasaOS Migration desktop app shows the report with a per-app
  import preview; the privileged Docker worker gains a read-only
  `compose-inspect` op (`docker compose config --format json` under
  `/DATA/AppData` only) whose normalized document is mapped into
  services, images, published ports, volumes and environment variable
  names — values are never kept. Ownership transition and CasaOS
  removal stay out of scope until the report and importer are stable
  and backup/rollback are verified.
- Admin-only host trash (proposal §7): deleting a Host Files entry moves
  it into the hidden `.rast-trash` directory on the same volume
  (same-filesystem rename, never a silent cross-volume copy) with its
  original path recorded in `host_trash`; the trash view lists items,
  restores them (409 on a name clash, missing parents recreated), deletes
  one permanently, or empties the whole trash of a root. The trash
  directory is hidden from listings and refused by normal file
  operations.
- Admin-only archive extract (proposal §7): `extract` in
  `POST /api/admin/files/actions` unpacks a `.zip`, `.tar`, `.tar.gz` or
  `.tgz` file into a new directory next to the archive (409 when the
  destination exists). It reuses the hardened package extractor with a
  host-side prescan: at most 10.000 entries, at most 1 GiB total, and no
  symbolic or hard links at all; a failed extraction removes the
  destination directory.
- Admin-only share binding to a host subfolder (proposal §7): an
  administrator binds an existing shared folder to a subfolder of a
  registered host root (`POST /api/admin/files/share-locations`), and
  the share then serves that host subfolder to its members instead of
  its RAST storage container. One binding per share (re-binding
  replaces it); the root must be registered and non-degraded, the
  relative path is validated with the symlink-refusing host resolver,
  and a read-only root caps the share permission to read. The share ACL
  still runs first (non-members get 404), host paths are only ever
  shown to administrators, and deleting the share or unregistering the
  root drops the binding. Unbind via
  `DELETE /api/admin/files/share-locations/{shareId}`. Managed in the
  Control Panel → Shares tab, which notes that quota does not apply to
  host folders.
- Tahap 5 step 2 (proposal §12, §14.5): staged, gated ownership
  transition from CasaOS to RAST. Mount adoption
  (`POST /api/admin/storage/casaos/mounts/adopt`) records an observed
  CasaOS-owned mount as a RAST managed mount — no mount syscall, and
  `/DATA` itself is never adoptable. App import
  (`POST /api/admin/storage/casaos/apps/{app}/import`) records a
  CasaOS app's Compose mapping as metadata only (migration `0038`,
  environment values never kept); autostart handover per app needs
  explicit confirmation, refuses on port conflicts, starts or stops
  nothing (RAST has no autostart engine), and is reversible. CasaOS
  removal is NOT implemented: a readiness endpoint lists all six gates
  and the removal endpoint refuses (409 with the unmet gates) until
  they pass — two gates cannot pass yet (no verified `/DATA` backup,
  no rollback path).

### Fixed

- Host file downloads read the checked inode (upstream `e916d19`): the
  download endpoint checked the path and then reopened it by name, so a
  name swapped for a symlink in between served the link's target. It
  now opens with `O_NOFOLLOW` and verifies the same inode, and the
  stream is capped at the checked size.

### Changed

- AI Agent is now called **RAST AI** everywhere RAST shows it (Control Panel
  app list, Ask AI, groups, docs). Its package id `ai-agent`, app id `agent`
  and `/api/ai/*` stay the same, so installs, data and updates carry on.

### Planned

- Project-key release signatures (minisign/cosign) in addition to the keyless
  build-provenance attestations; the installer already supports fail-closed
  verification via `RAST_REQUIRE_SIGNATURE`.
- Provenance enforcement inside `rast update` (today: SHA-256 + version probe;
  attestations can be verified manually or with the installer).
- Automated restore drills and a documented JSON schema for backup manifests.
- Static musl builds are **not** planned for 0.1.x (see
  [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md)).

## [0.11.0] - 2026-11-30

### Added

- **Control Panel → Security**, laid out like a NAS control panel: tabs
  Security, Account, Firewall, iptables, fail2ban, Protection, Certificate
  and Advanced, each with blue section headings and Reset / Apply at the
  bottom.
  - *Security*: sign out browsers after a period without activity (logout
    timer, shared by every RAST tab of a browser), sign everyone out when RAST
    restarts, the web protections RAST always sends (CSRF, CSP, frame
    ancestors, secure cookies) and the trusted proxies.
  - *Account*: enforce 2-factor authentication for administrators or all
    users (moved here from Settings), and account lockout with its number of
    failed sign-ins and lock time.
  - *Firewall*: turn ufw on or off (with a check of open ports first),
    firewall notifications, and the rule list with Create and Delete (ufw
    rules written through the root helper, checked word by word and audited);
    blocked packets per hour with top sources and ports, and open ports and
    who can reach them.
  - *Protection*: Auto Block turns away an address after too many failed
    sign-ins within some minutes (for a number of days or for good), with an
    allow list and a block list (addresses or networks).
  - *Certificate*: the SSL certificates of this server's domains as a list,
    each with its expiry date in its status colour and details under its
    chevron. Domains of RAST's address, Cloudflare Tunnel, nginx, Apache and
    Caddy are found by themselves, more can be added (any port), and each is
    checked with a TLS handshake every 6 hours. Administrators get a
    notification before one expires (14 days by default, adjustable), at 3
    days, when it expires and when a check keeps failing.
  - *Advanced*: how the CPU stands against Spectre, Meltdown and their kin,
    and whether the kernel starts with `mitigations=off`.
  - *iptables* and *fail2ban*: see below.
  Administrators also get a notification when the firewall or fail2ban stops,
  and when Auto Block blocks an address. Every tab follows changes live.
- **Control Panel → Security → iptables**: every iptables rule as a table
  per chain (IPv4 and IPv6, Filter and NAT), with each chain's policy, the
  program that made it (ufw, Docker, fail2ban, Tailscale…) and a click from a
  rule to the chain it jumps to; the raw `iptables -S` output below.
- **Control Panel → Security → fail2ban**: install fail2ban with one click,
  turn it on or off, set SSH protection (failed sign-ins within minutes ban
  an address for some minutes or for good, addresses never banned), see each
  jail with its banned addresses (Ban / Unban) and failed SSH sign-ins.
  RAST writes its settings to `/etc/fail2ban/jail.d/rast.local` and checks
  them with `fail2ban-client -t` before reloading.
- **One-click installs** from Control Panel → Security: fail2ban, ufw (on the
  Firewall tab when the server has no firewall yet) and the CPU's microcode
  package (Advanced), with apt's progress live in place of the button.
- **Control Panel sidebar** in groups (Personal, File Sharing, Connectivity,
  System) that fold away and stay folded, with a search box that finds pages
  and the tabs inside them (for example "iptables", "2fa", "dns").
- **Control Panel → Network** (read-only), in the same style: *General*
  (server name, default gateway, DNS servers, search domains, proxy, and the
  netplan files that set the network up), *Network Interface* (every
  interface with its state, addresses, DHCP, MAC, MTU, link speed, Wi-Fi
  network and signal, hardware and live traffic; Docker networks and
  container links folded away) and *Static Route* (IPv4 and IPv6 routing
  table). It looks again every 5 seconds while open.
- **Backup → full-server rollback snapshot**: besides RAST's database and
  configuration, a backup can hold the server itself (`/etc`, `/srv`,
  `/opt`, `/usr/local`, `/var/www`, `/home`, `/root`, cron, the package and
  service lists), Docker volumes and dumps of PostgreSQL, MySQL/MariaDB,
  MongoDB and Redis found on the host. Archives use pigz and stay on one
  file system. `sudo rast restore --from … --system --yes` brings the whole
  server back, optionally re-importing the databases and reinstalling the
  packages.
- **Backup → off-site copies** to S3-compatible storage (Cloudflare R2, AWS
  S3, Backblaze B2, MinIO), with the secret key stored encrypted; old
  copies there can be pruned along with the local ones.
- **Backup → Test restore**: restores an archive into a throwaway folder and
  checks it (database integrity, server snapshot, Docker volumes, database
  dumps) without touching the live server; a button on the toolbar and on
  every archive.
- **Backup retention** of 1 to 7 days: older backups are removed by
  themselves.
- **Required 2-factor authentication**: when it is required for
  administrators or everyone, an account without 2FA is asked to set it up
  right after signing in, before anything else opens.

### Changed

- Pages update by themselves, so their Refresh buttons are gone: Control
  Panel → Profile, Network and Security (a "Live" mark shows the last look),
  Mail, Studio and Docker. Terminal opens by itself once it is turned on.
  Open dialogs (Recently turned away, Allow/Block List) update live too.
- Control Panel → Settings shows the 2FA requirement and links to Security
  → Account, where it is set.

### Upgrade notes

- Database schema v31 (migration 0031, backup retention days). Going back to
  0.10.x needs the backup `rast update` makes before it.
- The firewall, iptables and fail2ban pages, the one-click installs and
  full-server snapshots work through the root helper: turn it on once with
  `sudo rast terminal enable` if Terminal is off.

## [0.10.1] - 2026-11-30

### Added

- **Per-user Two-Factor Authentication (TOTP 2FA).** Every account can enable
  RFC 6238 TOTP 2FA from **Control Panel → Profile → Two-factor
  authentication** by scanning the setup QR code (or entering the Base32 key)
  in Google Authenticator, Microsoft Authenticator, 1Password, Bitwarden,
  Authy, or Apple Passwords, with 8 single-use recovery codes. When enabled,
  sign-in requires username and password first, followed by a 6-digit
  authenticator code or recovery code (`/api/auth/login/2fa`). Administrators
  can see 2FA status and reset 2FA for locked-out accounts.

### Fixed

- **Realtime re-subscription reliability.** `RealtimeStore` now cleans up and
  re-attaches stream listeners cleanly when all subscribers for an event kind
  leave and subscribe again (e.g., closing and reopening Mail).
- **Mail viewer theme and refresh handling.** HTML messages without an explicit
  light page canvas follow the active RAST theme instead of forcing a white
  background, and concurrent mail refreshes are queued cleanly without racing.

## [0.10.0] - 2026-11-30

### Added

- **Control Panel for every account (with restricted non-admin access).**
  Control Panel is now always open to every signed-in user (cannot be denied
  by group or direct policy, and the desktop context menu enables it for all
  accounts). Non-administrators can manage their own **Profile** and
  **Appearance**, and view read-only pages for **My Groups** (their own groups
  and effective app access), **Shared folders** (only folders granted to them),
  **Storage** (personal quota, used space and file breakdown), **Mail** (own
  addresses and service status) and **Components** (service health status and
  safe basic system info via `GET /api/system/summary`, without exposing
  server paths, other users, database sizes or configuration). Administrator
  sections (**Update**, **Settings**) remain hidden and all administrative
  endpoints stay role-gated.

### Fixed

- **Control Panel and Mail update live.** The browser listened only for a
  fixed list of event names, so `mail.changed` and `system.update` never
  reached Mail or Control Panel → Update; it now listens for every kind an
  app subscribes to. Control Panel → Mail follows other administrators'
  changes, the queue, mailboxes fetched elsewhere, the mail server and
  incoming mail (new `mail.admin` event), and redraws the status inside its
  open dialogs. Mail follows settings, new shared addresses and group
  membership. Profile and the Users sessions list follow sign-ins, sign-outs
  and revoked sessions (new `session.changed` event); Users shows sign-ins
  and lockouts as they happen.
- **Every app updates live.** Applications hears Docker's own change stream
  (a new `events` op of the Docker helper passes on `docker events` as type
  and action only), so containers that crash, stop or start outside RAST,
  and images or volumes other tools change, show at once, also on an open
  container page; the container list poll drops from 8 s to a 32 s
  fallback. Sandbox Studio follows projects changed, started, stopped or
  ended elsewhere and new log output (`studio.changed`, `studio.logs`)
  instead of polling logs every 3 s. Terminal lists shells opened, closed or
  ended in another window or device (`terminal.changed`). The desktop's
  taskbar and Start follow the signed-in account's own changes.

## [0.9.24] - 2026-11-30

### Added

- **Mail: every way in and out** (migration 0028, [docs/MAIL.md](docs/MAIL.md)).
  Receiving now also works through RAST's own SMTP server on port 25
  (STARTTLS with your certificate or one RAST makes, SPF/DKIM/DMARC checks,
  never a relay), mailboxes elsewhere fetched over IMAP every two minutes
  (Gmail, Outlook, hosting providers, …), and a webhook for Mailgun,
  SendGrid, Postmark or anything that posts the raw message: side by side
  with Cloudflare Email Routing. Sending goes through Cloudflare, any SMTP
  service (with presets), or straight from this server to the recipients'
  servers, signed with a DKIM key RAST makes: a public IP address is enough.
  Mail to other domains waits in a queue and is tried again for up to three
  days. **Control Panel → Mail → DNS records** lists and checks MX, A, SPF,
  DKIM, DMARC and PTR. **Allow ports below 1024** adds the systemd drop-in
  for port 25 through the terminal helper.

- **Mail** (new app, migration 0027, [docs/MAIL.md](docs/MAIL.md)): email
  on the server's domain in a Gmail-like window. Every account gets
  `username@domain` by itself; administrators make shared addresses
  (`dev@domain`) for accounts and groups, and one account may hold many.
  Inbox, Starred, Sent, Drafts, All mail, Spam and Trash per address or all
  together; conversations; Gmail-style search (`from:`, `has:attachment`,
  `is:unread`, …); compose with Cc/Bcc, attachments, formatting and drafts
  kept while typing; replies, reply all and forwards; HTML mail in a
  sandboxed frame without scripts and with web pictures on request; a
  notification for new mail. Mail between the server's addresses stays on
  the server; mail from outside arrives through a Cloudflare Email Worker
  that signs what it posts to `POST /api/mail/inbound`; mail to outside
  leaves through Cloudflare Email Sending or any SMTP server.
  **Control Panel → Mail** sets the domain, receiving (secret, Worker code,
  steps), sending (Cloudflare token or SMTP, Test) and the addresses.
  `users`-scope backups include the messages (`users/mail/`).
- **Control Panel → Update**. RAST looks for a new release on GitHub
  (90 s after it starts, then every 6 hours, or on **Check now**), and
  tells administrators once per version in Notification Center. The page
  shows this version, the new one and its notes. **Update now** backs up
  the database, installs the new release through the root terminal helper
  (`rast update --version <new>` as root) and restarts RAST. The page
  follows the restart, and the outcome arrives as a notification. Without
  the helper the page shows `sudo rast update`. **Restart helper** brings
  the root helper onto the installed version. API: `GET
  /api/system/update`, `POST /api/system/update/check`, `.../install` and
  `.../helper-restart` (administrators).
- **Shared workspace for a group** (Control Panel → Groups → edit a group,
  migration 0026). One switch gives the group a shared folder named like
  it (`/shared/<group>`, made when missing; a shared folder of that name is
  taken over), Read & Write for every member whatever the folder rules
  say, first in each member's File Station with a group icon. Members keep
  their own home. Turning it off, or deleting the group, keeps the folder
  and its files. Audited `group.workspace_update`.
- Host API 6: commands on `/v1/terminal/run` take environment variables
  (`env`), kept out of the command's text; an older terminal helper runs
  them without and says `envDropped`.
- Host API 7: `GET /v1/groups` tells each group's shared workspace folder
  (AI Agent gives such a group a space of its own).

### Fixed

- The terminal helper's environment test reads the shell's command line
  with `ps` where `/proc` is missing, so the macOS build passes again.

### Security

- `cargo audit` in CI ignores RUSTSEC-2023-0071 (Marvin timing side
  channel in `rsa` 0.9, pulled in by `mail-auth` for the DKIM signing key)
  until `mail-auth` moves to the patched `rsa` 0.10. The key signs outgoing
  mail in the queue, so no per-signature timing is visible from outside.

## [0.9.23] - 2026-11-29

### Added
- **Universal bottom-right notifications & persistent Notification Center**: SQLite-backed per-user notification history (`0025_notifications.sql`, `/api/notifications`), real-time SSE sync (`notification.created`, `notification.changed`), and a tray bell Notification Center with unread badges, `All` / `Unread` / `Alerts` filters, Do Not Disturb, Mark all read, Clear, and click-to-open target apps.
- **All apps supported (current and future)**:
  - Built-in & Window SDK v1 apps receive an app-scoped `ctx.toast` (automatically labelled and persisted) plus structured `ctx.notify(...)`.
  - Web page apps can dispatch `<app>:notify` or call `window.rastNotify(...)` via `web_bridge.js` (also added to `rast-package-template`).
  - Packaged app servers gain Host API v5 `POST /v1/notifications` over `host.sock`.
- **Automatic system activity notifications**: background jobs (backups, package installs/updates, file tasks, Docker, Sandbox Studio) and Studio app packaging emit notifications upon completion or failure.

## [0.9.22] - 2026-11-29

### Changed

- **Non-destructive wallpaper display framing & zoom.** Uploaded wallpapers now
  stay untouched at full original resolution on the server; framing adjustments
  (focal point `cropX`/`cropY` and display `cropZoom`, schema v24) are stored
  as lightweight appearance settings and applied at display time. Open
  **Adjust framing…** in **Personalize** or **Control Panel → Appearance** (or
  the framing button on any uploaded wallpaper) to drag and zoom with live
  desktop preview at any time without re-uploading or duplicating files.

## [0.9.21] - 2026-11-29

### Fixed

- **AI Agent can work in PdfCraft and FigCraft.** They put their page
  command API (`window.pdfcraft`, `window.figcraft`) on the page only when
  its address says `?control`, which RAST's web page windows never did, so
  AI Agent's `use_app` found no commands there. RAST now opens every web
  page window's page with `?control` (the Craft web host contract's
  opt-in; pages that know no such flag ignore it), in the browser and in
  AI Agent's windows on the server.

### Added

- **Interactive crop dialog for custom wallpapers.** Choosing a custom image in
  **Personalize** or **Control Panel → Appearance** now opens a crop modal with
  **Match screen**, **16:9**, **21:9**, **4:3**, and **Original** presets, drag
  repositioning with edge clamping, zoom controls, live output dimension
  preview, and a **Use original** bypass option.
- **Sandbox Studio and `/app/<slug>` deployments.** Run, preview, and deploy
  web or desktop apps directly from Sandbox Studio, or package them as RAST
  apps.
- **App packages grouped under Apps in App Center.** Package apps (such as Code
  Editor and Craft apps) now group alongside apps while language runtimes stay
  under Runtimes.
- **Refreshed README and daily repository activity badges.** Updated
  documentation, refreshed clean screenshots, and added GitHub-native daily
  download and view badges published to the `repo-stats` branch.
- **Commands outlive a restart of RAST (host API 4).** A command an app
  sends with a `runId` (`/v1/terminal/run`, `/v1/sandbox/run`) runs to its
  end in the terminal helper while RAST restarts, and its answer is kept
  for an hour (`/v1/terminal/run-result`, `/v1/sandbox/run-result`). AI
  Agent uses it to go on with a reply after RAST restarted, also when the
  reply itself deployed RAST. The root helper keeps answers after
  `sudo systemctl restart rast-terminal`; until then it answers as before.

- **Web page apps keep their settings and what they store.** Their pages
  run in a sandbox without browser storage, so WordCraft and the other
  Craft apps started fresh every time: the theme, recent items, "Don't show
  this again" and added fonts were gone. RAST now gives the page
  `localStorage` and IndexedDB and keeps both for each account on the
  server (`/api/webstorage/<appId>`, schema v22): they come back in every
  window and follow the account to other browsers. Each account has its
  own; one app keeps at most 256 MB for an account (5 MB of it in
  `localStorage`, as browsers allow).
- **Apps' windows on the server (host API 2).** An app's server can now run
  a web page app for an account on the server, as AI Agent does so its work
  in WordCraft goes on after the person closes RAST: `/v1/info` gives RAST's
  own address (`localUrl`), `/v1/users/{id}/apps/{appId}` the app's page,
  `/v1/files/bytes` reads and writes an account's files as they are (up to
  64 MiB), and `/v1/users/{id}/webstorage/{appId}/…` reaches the account's
  storage of the app.
- **Every app's window on the server (host API 3).** An app's server may
  open a session of an account for a window of RAST's own window code on
  the server (`/v1/users/{id}/window-sessions`, 12 hours at most, listed
  in the account's Sessions as "RAST app window on the server" and
  audited as `auth.window_session`): RAST's page at its own address with
  `?window=<appId>` then shows that app's window alone, maximized, and
  saves nothing of the desktop. AI Agent works in Code Editor, File
  Station and the other apps this way with the person's browser closed.
  `/v1/users/{id}/apps` says each app's `window` kind, and RAST takes
  changes from its own address on the server as from its public one.
- **Any web page app can take RAST files and other apps' requests.** The
  web bridge takes an element marked `data-rast-app` (with an id) as
  well as a Craft app's canvas, and an app's `ready` event as its start,
  so a plain web app (such as the package template's example) follows the
  same contract as the Craft apps.

### Fixed

- Apps writing a text file larger than 2 MB through the host API
  (`/v1/files/write`) were refused before RAST's own 10 MB limit applied.

## [0.9.20] - 2026-11-28

### Added

- **Craft apps work with your RAST files.** A web page window whose app
  follows ArtCraft's Craft web host contract (WordCraft, PdfCraft, CADCraft,
  GridCraft, FigCraft, DeckCraft, FilmCraft, LightCraft) now runs in its
  same-document host mode: RAST serves the page with a small bridge script,
  in the same sandboxed origin. The window opens the file it was opened with
  (`{ path }`, as File Station's "Open with" and AI Agent pass it); Save
  writes that file back; Save As and exports ask for a folder (and before
  replacing a file). The title shows the file and a dot while there are
  unsaved changes. The app still reaches nothing of RAST: only the window
  talks to it, and the window decides where a save goes.
- **Apps can ask other apps' windows to do something.** `ctx.onRequest`
  lets a window answer requests; `ctx.desktop.request(appId, method,
  params)` hands one to the app's topmost window (opening the app first when
  none is open). A Craft web page window answers through the app's page
  command API (`window.<app>.request`: its commands, document and window
  state, typing, screenshots), so AI Agent 1.8.0 can work in it.
- The host API's app list says which apps' windows may answer requests
  (`commands` in `GET /v1/users/{id}/apps`).

### Changed

- A web page window may name the files it opens (`app.window.opens`), so
  File Station offers "Open in <app>" for them; RAST 0.9.19 refused `opens`
  on web page windows.
- A web page window's page is fetched again each time (it carries RAST's
  bridge); its address changed once, so pages browsers kept from before
  load anew. The app's other files stay cached for good.

## [0.9.19] - 2026-11-28

### Added

- **Ask AI from RAST's apps.** File Station (an item's menu), Activity Logs
  (an entry's details), Resource Monitor (the toolbar, with the latest
  readings), Docker (a container's logs) and Terminal (the selection, or
  the latest output) open AI Agent on a new chat with that text in its
  message box, for the person to finish and send. The action shows for
  accounts that may open AI Agent; it fills the message box with AI Agent
  1.7.0 or later.
- **An account's apps in the host API.** `GET /v1/users/{id}/apps` lists the apps
  an account may open, with the files each one opens, so an app such as AI
  Agent can open them for that person.
- **Open with.** An app's window can name the files it opens
  (`app.window.opens`: a kind such as `text`, `image` or `pdf`, or an
  extension like `.py`). File Station offers "Open in <app>" for those
  files in the item menu, the details panel and the preview, and a file
  without a preview opens in the first such app on a double-click. The app
  opens with the parameters `{ path }`.
- **Web page windows.** An app's window may be a web page
  (`app.window.entry` ending in `.html`), such as the Craft apps'
  WebAssembly builds. The desktop shows it in a frame sandboxed without
  `allow-same-origin`: it runs in an opaque origin with no session, no
  access to RAST's API and no storage, so its settings last until the
  window closes. RAST serves the page's folder at `/api/appweb/<key>/…`
  (the key is an HMAC of the app's id, version and revision with the
  server's secret, handed out only with `/api/appfiles` to accounts that
  may open the app), with `.wasm` as `application/wasm`, CORS for the
  opaque origin, a policy that allows the page's inline scripts and
  WebAssembly inside the sandbox, and immutable caching. Clicking into the
  frame brings its window forward.
- **Server components in App Center.** A new section lists parts of the
  operating system that RAST's apps use, installed by an administrator
  with one click: LibreOffice (Writer, Calc, Impress), which AI Agent uses
  to show Word, Excel and PowerPoint files as pages. apt installs a fixed
  list of Ubuntu packages from the server's own sources, in a systemd unit
  started by the root terminal helper, so a long download finishes even if
  RAST restarts; the tile shows apt's progress. Its page lists the parts,
  what Install adds and the installed version. `POST
  /api/packages/components/{id}/install`; `GET /api/packages` lists
  `components`.
- **Web pages in frames.** The page policy lets frames show HTTPS sites
  (`frame-src 'self' https:`), for AI Agent's panel, which opens a linked
  web page beside the chat when the site allows framing. Each one is a
  sandboxed frame of the site's own origin: it reaches nothing of RAST's.
  Scripts, styles and connections stay RAST's own.

### Changed

- **App Center apps open for every account, with their own icon.**
  Installed package apps join the access policy: they appear in group and
  account rules, the Applications folder and pinning. An app with only a
  window (no server program) does just what the person could already do
  through RAST's API, so every account may open it unless a rule says
  otherwise; apps with a server program still need an administrator's
  grant. The desktop shows each package app's own icon (from its manifest,
  or the catalog's when the manifest has none) wherever app icons appear.
- **The catalog builder takes any app package**, beyond AI Agent: releases
  tagged `<id>-v<version>` in the package's `releaseRepos`, checksums from
  `SHA256SUMS`, build-provenance attestations verified; a window-only app
  needs no server program. A web page app's catalog version notes that
  RAST shows it in a sandboxed window of its own origin, and app packages
  besides AI Agent are credited to their repository's release workflow.
- **New package releases show within minutes.** Between the full catalog
  checks (every `packages_check_interval_minutes`), RAST looks every three
  minutes whether the published catalog changed (HEAD requests: each
  redirect's target and the file's ETag, date and size) and checks it
  then. App Center, and apps with their own Update button such as AI
  Agent, show a new release soon after it is published, without a restart.

### Fixed

- **AI Agent's sign-ins get their OAuth clients again.** App packages start
  with a cleared environment, so since AI Agent became a package its
  Antigravity, Gemini CLI and iFlow sign-ins lost `RAST_*_CLIENT_ID` /
  `RAST_*_CLIENT_SECRET` from `/etc/rast/rast.env`: a token refresh failed
  with "sign-in needs its OAuth client". RAST now passes an app package
  exactly those settings (names `RAST_<NAME>_CLIENT_ID` and
  `RAST_<NAME>_CLIENT_SECRET`) from its own environment, nothing else.

## [0.9.18] - 2026-11-28

### Changed

- **AI Agent moved out of RAST.** Its source, tests, API reference and
  releases live in the package repository
  ([Enricko/rast-packages, `apps/ai-agent`](https://github.com/Enricko/rast-packages/tree/main/apps/ai-agent)),
  built against a pinned RAST commit, so AI Agent changes ship as App Center
  updates without RAST changes. RAST no longer contains a built-in AI
  Agent: install it from App Center (a server that used the built-in one
  keeps its data: the package takes it over on its first start, as
  before). The `rast-ai-agent` program, `migrations-agent/` and
  `.github/workflows/ai-agent.yml` left this repository; AI Agent's changes
  since 0.9.17 (1.1.0–1.3.0) are in its own changelog.
- `rast catalog discover` takes AI Agent's versions from
  `packages.ai-agent.releaseRepos` (GitHub `owner/name`, newest home first;
  default `Enricko/rast`) and verifies each archive's build provenance
  against the repository that released it.
- **AI Agent installs and updates from its own tile in App Center.** When
  the catalog offers AI Agent's package, the AI Agent tile under Apps says
  which version is available and offers Install (later Update, with the
  progress on the tile), and opens the package's page with its versions.
  The package no longer shows a second "AI Agent" tile under Runtimes; the
  Updates view still lists it when an update is ready. App Center's package
  list names the app an app package provides (`appId`).

### Added

- **Package Center apps' open windows follow an update.** When an app
  package changes version (updated in App Center, or from the app itself),
  its open windows open again on the new version, where they were and with
  what they kept (parameters, scroll, typed text, dialogs), without a page
  reload.
- `api::router_with(state, routes)`: more signed-in routes behind RAST's own
  sign-in and app access checks (AI Agent's tests mount its API with it).
- Database schema v21: plan sign-ins of one person to the same plan become
  accounts of one provider in the AI Agent data an older RAST kept, before
  the package takes it over.

### Fixed

- **File Station shows PDFs in Chrome again.** Its preview put the PDF in a
  sandboxed frame, where Chrome refuses to show PDFs (a "blocked" page
  icon); the frame is now a plain one, and the preview's own `sandbox`
  content security policy still keeps anything in the file from running.

## [0.9.17] - 2026-11-27

### Added

- **AI Agent**, a new app installed from App Center: chat with AI agents on
  models an administrator connects. Providers: Anthropic, OpenAI, DeepSeek,
  OpenRouter, a local Ollama or any OpenAI-compatible endpoint, as many
  accounts of each as needed (API keys are stored encrypted and never shown
  again). Administrators set up agents (a personality, a model and skills),
  skills (reusable instructions) and limits (which providers an account or
  group may use and how many tokens per day and month), see usage, and can
  read everyone's chats (each read is recorded in the activity log). Each
  account has its own chats; replies are written on the server and stream
  live to every open page, so a reload or another device picks a reply up
  where it is, and Stop works from any of them. Reasoning models show their
  thinking; replies render Markdown (code blocks with Copy, tables, lists).
  Database schema v11.
- **AI Agent tools**, each asking first: agents can list, read, find and
  write the person's files (with File Station's checks and quota), run a
  command (administrators: as root on the server through the Terminal
  helper; accounts granted Terminal: in their own sandbox), open public web
  pages and search the web (Brave, Tavily or SearXNG, set up under Settings →
  Tools). Every call shows as a card in the chat with what it would do
  (the command, the file's content) and runs only once the chat's owner
  allows it; "Allow for this chat" skips asking for that tool (never for
  commands), and writing a message or Stop instead skips the request. A
  waiting request survives reloads and restarts; calls that ran are in the
  activity log. Administrators choose each agent's tools. DeepSeek's thinking
  models get their reasoning back between tool steps, and models without
  tool support answer without tools. Database schema v12.

- **26 AI providers** to choose from when adding one: Anthropic, OpenAI,
  Google Gemini, xAI, DeepSeek, Mistral, Moonshot Kimi, Z.ai, Alibaba Qwen,
  MiniMax; OpenCode Zen and OpenCode Go, OpenRouter, Vercel AI Gateway, Hugging
  Face; Groq, Cerebras, Together AI, Fireworks AI, NVIDIA NIM; Ollama, LM
  Studio, vLLM, llama.cpp; and any OpenAI- or Anthropic-compatible endpoint.
  OpenCode's models each go over their own protocol (Claude over Anthropic
  Messages, the rest over chat completions), read from its model list; free
  models only OpenCode's apps may call are left out of the list.

- **Effort and permissions in AI Agent's message box.** An Effort chip sets
  how hard the model thinks in a chat (Auto, Low, Medium, High, Max; sent as
  Claude's effort or the OpenAI-style `reasoning_effort`, lowered when a
  model does not have that level), and new chats start from the last one
  chosen. A permission chip chooses what the agent may do without asking:
  ask every time, read files, change files, files and the web, or
  everything (commands too: as root for administrators, who confirm it
  once; read-only on the server for everyone else). Database schema v13.

- **AI Agent on the server, read-only for everyone but administrators.**
  New tools list and read the server's own files. For accounts that are not
  administrators, agents may read only what any account on the server could
  read, never RAST's data, people's files (those go through the file tools
  and their permissions), home folders, network and account secrets, other
  processes' details, or files whose name says secret (`.env`, keys,
  `*password*`, databases); secret values in what they read show as
  `[hidden]`. Their commands now run on the server too, but read-only: as
  `nobody` in a throwaway systemd sandbox where the whole file system is
  read-only (a scratch `/tmp` is discarded), the same places are hidden,
  there is no network, no privileges can be gained, other processes are not
  visible, and services can be checked but not started or stopped. Changes
  stay limited to their own RAST files and the shared folders they may
  write to. Administrators can turn this off under Settings → Tools.

- **AI spending and weekly limits, and usage per account.** Limits can now
  cap tokens per day, week (Monday to Sunday) and month, and spending in
  dollars per day, week and month. Prices come from each provider's model
  list where it publishes them (OpenCode, OpenRouter) and can be entered or
  changed per model under Providers; every reply keeps the cost it had when
  it was made. Settings → Usage shows each account's tokens today, this week
  and this month and what it spent; opening an account shows its limits with
  how much is used, its tokens per day for the last 30 days, and its use per
  model. People see their tightest limit under the chat list. Database
  schema v14.

- **A price for every AI model.** Settings → Prices lists each provider's
  models with their input, output, cached-input and cache-write prices and
  where each comes from: a price set there, the provider's own model list
  (OpenCode, OpenRouter, Vercel; asked again every day and on "Update
  prices"), or a built-in list of 119 models and 53 name patterns taken from
  9router's price table, with Anthropic's published prices for Claude.
  Local providers (Ollama, LM Studio, vLLM, llama.cpp) are free unless
  priced. Input read back from a provider's prompt cache is now counted
  apart and billed at its own, lower price, so spending limits match what
  providers charge. Prices moved out of the provider form. Database schema
  v15.
- **Peak-hour and long-prompt prices.** Where a provider's list prices a
  model higher at certain times (OpenCode's peak hours, e.g. twice the price
  on weekdays 01:00–04:00 and 06:00–10:00 UTC, or from a date on) or for
  long prompts (e.g. above 200K input tokens), usage is counted at the price
  that applied when the reply was written. Settings → Prices shows these
  rules under each model.
- **Sign in with your ChatGPT plan (Codex).** An administrator can add
  ChatGPT Codex by signing in with their own ChatGPT plan instead of an API
  key, the way 9router and OpenCode do it: "Continue with ChatGPT" opens
  OpenAI's sign-in (the Codex CLI's OAuth client, with PKCE), then the
  address the browser lands on (`http://localhost:1455/auth/callback?…`) is
  pasted back into RAST. Only the account that signed in can chat with it,
  since a plan is one person's. Replies count toward the plan's Codex
  limits, not toward RAST's spending (priced "In your plan"). RAST
  refreshes the sign-in itself, one refresh at a time, and the tokens are
  stored encrypted and never shown. Using a plan outside OpenAI's own apps
  is not officially supported, and the dialog says so. Database schema v16.
- **Sign in with your other subscription plans.** The plan sign-in started
  with ChatGPT Codex now covers Claude Pro/Max, Grok (X Premium), GitHub
  Copilot, Google Antigravity, Gemini CLI, Qwen Chat, iFlow and Kimi: add one
  by signing in with your own account instead of a key, the way 9router,
  OpenCode and the providers' own CLIs do it. Google Antigravity follows the current
  Antigravity CLI's wire (its `aicode` scope and user agent); when Google
  answers only its shared consumer project (`aicode-consumers`), which
  generation refuses, the sign-in onboards again and falls back to a stable
  per-account project id — older sign-ins that stored the shared project
  repair themselves before the next request. Its chat traffic omits
  `requestType` (Google answers a request naming `agent` with a false
  `429 RESOURCE_EXHAUSTED`), sends no `x-goog-user-project` quota header
  (Google validates it as a real Cloud project, which Antigravity's consumer
  project is not), and signing in again re-reads the account's model list
  instead of keeping the built-in fallback. A browser flow opens the
  provider's page (PKCE, a checked state) and takes back the address the
  browser ends on; GitHub Copilot, Qwen and Kimi instead show a code to type
  on the provider's site, and RAST polls for the tokens. Claude can also
  import the Claude Code login already on the server instead of a browser
  round trip. Only the account that signed in can chat with the provider,
  administrators included, and replies count toward that plan's limits
  rather than RAST's spending (priced "In your plan"). Tokens are stored
  encrypted, never shown, and refreshed by RAST ahead of expiry, one refresh
  at a time. Settings → Providers shows who is signed in and the plan, with
  Sign out (the provider and its models stay for the next sign-in) and, for
  Claude, Import from Claude Code. Each provider's dialog says where it
  draws the line on using a plan outside its own apps. Antigravity, Gemini CLI
  and iFlow read their OAuth application client from the server's environment
  (`RAST_ANTIGRAVITY_CLIENT_*`, `RAST_GEMINI_CLI_CLIENT_*`, `RAST_IFLOW_CLIENT_*`,
  see docs/CONFIGURATION.md), so no credential is kept in the repository and a
  deployment can use its own OAuth client. Database schema unchanged (the
  sign-in was already stored with each provider).
- **Apps as App Center packages.** App Center can install a desktop app
  from the official catalog as an `app` package: its window, and optionally
  its own server program, which RAST starts, restarts if it stops (1 s up to
  60 s apart) and updates with the package. Requests to the app's API pass
  RAST's sign-in, CSRF and access checks first and reach the app with the
  signed-in account (never cookies); the app asks RAST for accounts, groups,
  live events, the activity log, File Station and commands through a
  versioned host API on its own socket. Its window loads from the package and
  uses RAST's dialogs, icons and live updates (window SDK v1). See
  docs/APP-PACKAGES.md. Database schema v20 (Package Center's table holds
  app packages).
- **AI Agent as its own program** (`rast-ai-agent`), ready to ship as the
  App Center package `ai-agent` so AI Agent updates without a RAST update.
  Installed, it takes over `/api/ai` and AI Agent's window, and on its first
  start takes AI Agent's data from RAST (dump and restore: chats, messages,
  usage, providers with their keys sealed again under the app's own key,
  agents, skills, limits, search settings and chat files); RAST keeps its
  copy. It keeps its own database (`agent.db`) and forgets the chats of
  removed accounts. Until the package is installed, AI Agent runs inside RAST
  as before.

- **The catalog tool lists app packages.** `rast catalog` finds AI Agent's
  releases (`ai-agent-v<version>` in RAST's repository, built for x86_64 and
  aarch64 by the new `ai-agent` workflow with build-provenance attestations),
  checks their SHA-256 against the release's SHA256SUMS, the GitHub asset
  digest and the attestation, checks the window files and runs the server
  program's `--version` on each architecture, and writes `app` manifests
  (with the package's own minimum RAST version) into the signed catalog.

### Changed

- **Artifacts in AI Agent.** When an agent writes something to keep (a web
  page or small app, an SVG picture, a document, a script), it opens in a
  panel beside the chat with Preview and Code, Copy, Download and (pages)
  Open in a new tab; asking for a change adds a new version, and the arrows
  go back to earlier ones. The chat shows a card for each; a click opens it
  again, and the open artifact comes back after a reload. Pages and
  pictures run sandboxed: their scripts run, without RAST's session, API or
  other network (only a few public script libraries). Narrow windows show
  the panel over the chat. Showing an artifact never asks first. Database
  schema unchanged.
- **Full screen.** A button at the bottom right of the taskbar (next to the
  theme switch) shows the whole desktop full screen and back; so do
  Ctrl+Shift+F (⌘⇧F on a Mac), "Full screen" in the desktop and taskbar
  right-click menus, and Esc leaves it. Hidden in browsers without full
  screen (iPhone).
- **AI Agent has a web browser.** Agents can open pages that need
  JavaScript, click, type into forms, scroll and go back, in a Chrome that
  belongs to the chat; each step shows a screenshot of the page in its card
  (click it for full size) and gives the model the page as text with what
  it can click or type into. It asks first like the other tools, and
  "Allow files and the web" and "Allow everything" include it. Chrome runs
  boxed in as an account without privileges, with only the public web
  within reach (this server and private networks are refused), and closes
  after 10 idle minutes or with its chat. Needs Google Chrome (Linux .deb)
  on the server and Terminal turned on; Settings → Tools says which.
- **AI Agent chats can be pinned.** "Pin to top" in a chat's menu (right
  click in the list, or the chat's ⋯ menu) keeps it in a Pinned group at the
  top of the list; Unpin sends it back to its day. Pinning leaves the chat's
  place in time as it is. Database schema v19.
- **AI Agent's chat list is divided by time:** Today, Yesterday, Previous 7
  days, Previous 30 days, then each earlier month of this year and each
  earlier year. Typing while the AI Agent window is in front writes in the
  message box, as in chat apps (keys in other fields and shortcuts stay
  where they are).
- **AI Agent takes files with messages.** Add images (PNG, JPEG, GIF, WebP),
  PDFs and text files (notes, code, CSV, JSON, logs) with the paperclip in
  the message box, by dropping them on the chat or by pasting a picture;
  they upload at once and wait above the text as chips (a picture shows its
  thumbnail, a file it cannot read says so). Models see images and PDFs as
  they are (Anthropic, OpenAI-compatible, Responses and Gemini each in their
  own format) and text files as their text. Sent messages show pictures and
  file chips that download. Up to 10 files of 10 MiB each per message and
  500 MiB per account; files live under `<data_dir>/ai-files` and go with
  their chat; files added but never sent go after a day. Database schema
  v18.
- **AI Agent shows what replies cost.** Each reply shows its estimated cost
  at the model's API price beside its tokens, the chat's header adds up its
  tokens and cost. Settings → Usage shows everyone together (today, this
  week, this month, a bar per day and each model, with estimated and counted
  cost), then each account with its estimated cost; a row opens the
  account's own days and models. Signed-in plans are estimated at what the
  same tokens would cost with a key, while spending limits still count them
  as free. Database schema v17.
- **AI Agent shows what a reply is doing.** While a reply is being written, a
  line under it says "Thinking", "Writing" or "Reading the results" with a
  timer that counts up, so a model that thinks for a while (Codex on Max)
  no longer looks stuck behind a lone cursor. Streamed thinking shows its
  time too, and a finished reply shows how long it took beside its tokens.
- **AI Agent's chat list** hides and shows with the button at its top (the
  chat gets the whole window; the header's button brings it back). In a
  narrow window it slides over the chat and closes again with its button,
  a click beside it or Escape; before, it could open but not close.
- **AI Agent's new look.** A new chat greets you with the agent's avatar and
  a few ideas to start from; the agent or model is a chip in the message box
  ("Asks before acting" beside it); replies show who wrote them; tool calls
  read as steps; thinking shows as a pill. Settings tiles show what is
  connected at a glance, providers are cards with their mark, and adding one
  starts from a searchable picker grouped by kind, then asks only for what
  that provider needs (a key with a link to get one; the address under
  Advanced), loads its models as soon as the key is in and lets you pick them
  as chips.
- **AI Agent shows each provider's logo** (from Lobe Icons, MIT) instead of
  its initials; custom endpoints and llama.cpp keep initials.
- **AI Agent's chat scrolls better.** It follows a reply as it streams only
  while you are at the end; scroll up to read and it stays put, with a
  button (marked when more came in) to go back down. A chat always opens at
  its latest message (it no longer takes the window's saved scroll position
  from another page), parts of a reply that are done stop redrawing while
  the rest streams (so clicks and selections there work), text fades under
  the header instead of being cut, and turns sit closer together.
- **An app's dialogs open in its own window**, as on other systems, instead
  of dimming the whole desktop: they cover only that window's content, move
  with it, and close when it closes. The title bar still moves, minimizes and
  closes the window, and every other window, the taskbar and the start menu
  stay usable meanwhile. Clicking the window's dimmed content draws
  attention to its dialog instead of closing it. Desktop dialogs (Sign out,
  Personalize, keyboard shortcuts) still cover the desktop.

## [0.9.16] - 2026-11-26

### Added

- **Sign out asks the same way on every device.** "Sign out?" now stays
  open like the other confirmations: it comes back after a reload or in a
  new tab and shows live on the account's other devices. Confirming signs
  out the device you confirm on (the others stay signed in) and closes it
  everywhere else; cancelling anywhere closes it everywhere. Signing in
  again never starts with it, also after a session ran out while it was
  open. Its message no longer says text in dialogs is lost (they have been
  kept since 0.9.14).

## [0.9.15] - 2026-11-26

### Added

- **Confirmations stay open too.** Move to recycle bin, Delete permanently,
  Empty recycle bin, Delete backup archive, Close this shell?, App Center's
  Uninstall, Remove, Make default and Use the system version, Delete
  consumer, Disable account, Revoke session, Revoke all sessions (its
  Active sessions list comes back under it), Delete shared folder, Reset
  appearance and Delete wallpaper in Control Panel, and Docker's Delete
  container, image and volume, Clean up images, Redeploy app and Manage as
  RAST app now come back after a reload or on another device, with the text
  typed in them (such as DELETE), and show live on the account's other
  devices. They never act by themselves: only a click does; answering on
  one device closes them on the others without running anything again; and
  after a reload one opens again only while what it is about is still there.
  Not kept: Sign out and Sign out other sessions (on another device they
  would mean that device) and the Personalize panel's reset (not a window).

### Fixed

- Escape in a dialog opened over another dialog closed both; it closes the
  top one only.

## [0.9.14] - 2026-11-26

### Added

- **Dialogs stay open with what you typed in them.** A dialog open in a
  window now comes back after a reload, in a new tab or on another device,
  with the text typed into it, and shows (and closes) live on the account's
  other open devices: File Station's New folder and Rename; Control Panel's
  Add user, Edit user, Create or edit group and New or edit shared folder;
  Backup Center's Create backup and Backup schedule; App Center's Install
  from GitHub and consumer editor; Docker's Pull image, Deploy application
  and Run (with the variable and volume rows you added). Passwords are
  never kept. Confirmations ("Delete …?") are not kept on purpose, so they
  never pop up on another device; neither is the rename prompt of an upload
  (the upload itself stops on a reload).

## [0.9.13] - 2026-11-26

### Added

- **Scroll positions and typed text follow the windows.** What a window
  shows is now kept with it: how far its lists and pages are scrolled, and
  text typed into its boxes and not saved yet (a search, a name, a note).
  Both come back after a reload, in a new tab or on another device, and
  follow live on the account's other open devices, within about a second.
  A phone or a screen of another width scrolls about as far down. Text in a
  box someone is typing in on a device is never replaced from another one.
  Passwords, one-time codes and card numbers are never saved or sent, and
  neither is the Terminal (its shell already keeps everything). Text typed
  in a pop-up dialog is still lost when the page reloads, since the dialog
  closes. Going back to 0.9.12 or older opens an empty desktop once (the
  older version cannot read the new session); nothing else changes.

## [0.9.12] - 2026-11-26

### Added

- **Windows stay in sync live between your devices.** With RAST open on
  several devices or tabs at once, each one shows a change made on another
  within about a second: windows that open or close, move, resize, get
  minimized, maximized or snapped, come to the front, and apps that go to
  another folder, tab or page. A smaller screen fits the windows on it
  without moving them on a larger one. A device that was asleep or offline
  catches up when it reconnects. When two devices change something at the
  same moment, the later change wins on all of them. Loading the desktop no
  longer saves the windows again when nothing changed.

## [0.9.11] - 2026-11-26

### Added

- **Windows stay open across reloads, tabs and devices.** The desktop keeps
  each account's open windows on the server. Reloading the page, closing the
  tab, opening a new one or signing in on another device brings back the
  same windows: the same apps, where they were, their size, whether they were
  minimized, maximized or snapped, which one was in front, and where each app
  was. File Station reopens in its folder or the Recycle bin, Control Panel on
  its tab, App Center on its list or package page, and Docker on its list or
  container page. Terminal shells were already kept by the server and
  reconnect. Phones show the windows full screen without changing their
  places on the desktop. Signing out keeps the windows for the next sign-in.
  This adds migration `0010` (schema v10), which an older binary cannot
  reverse: going back to 0.9.10 or older needs the database backup that
  `rast update` takes before migrating.

### Fixed

- **Phones show the window you switch to.** With two or more apps open on a
  phone, switching to one of them could leave the screen empty: only the
  first window in the page could be shown.

## [0.9.10] - 2026-11-26

### Fixed

- **App Center lists the runtimes the server actually runs.** When the
  database was restored from an older backup, or RAST was rolled back, App
  Center lost track of runtimes installed after that point. Their files stayed
  in place and the terminal kept using them. So Python offered an update to
  the version already running, and Rust showed Install although `rustc`
  worked. Now, when RAST starts and after each catalog check, App Center
  records such versions again. It does this only when their files match the
  signed catalog exactly and pass their version checks. The version a terminal
  runs becomes the default again. Recovered versions show as installed by
  "App Center (recovered)" and are recorded in Activity Logs
  (`package.recover`).

## [0.9.9] - 2026-11-26

### Fixed

- **Flutter installs from App Center.** App Center gave every unpacked file
  the time of the install instead of its time in the archive, so Flutter
  took its own tool for out of date and tried to rebuild it during the
  install check, which failed. Unpacked files now keep their archive times;
  this also lets Python use its precompiled `.pyc` files again instead of
  recompiling its standard library in memory on every start (for Python
  versions installed from now on).

## [0.9.8] - 2026-11-26

### Added

- **Thirteen more runtimes in App Center**, each installable, updatable and
  removable like Python, Go, Node.js and PHP, with their logos:
  **Rust** (rustc, cargo, rustfmt, clippy), **Java** (Eclipse Temurin JDK 8,
  11, 17, 21, 25 and 27), **Kotlin**, **Gradle**, **Maven**, **C/C++**
  (Clang/LLVM with clang++, lld and lldb), **CMake**, **Zig**, **C#/.NET
  SDK**, **Bun**, **Deno**, **Flutter** (with Dart) and **Composer**. They
  come from the signed catalog, every download checked against its
  publisher's checksums and signatures, and run in terminals (root shells and
  sandboxes) through App Center's command links like the other runtimes.
  Already-installed copies (from apt or by hand) are detected and offered an
  update. Note that Clang/LLVM takes about 12 GB once unpacked.
- **Flutter runs from the shared, read-only install.** Flutter writes into its
  own folder on every start, so each user runs it from a mirror in
  `~/.cache/rast-sdk` (real folders, links to the shared files, copies of the
  small files Flutter rewrites; about 80 MB), built on first use and rebuilt
  after an update. Manifests can ask for this with `runtime.mirror`.
- Sandbox shells now include the C toolchain (`build-essential`,
  `pkg-config`): Rust, Clang and Go with cgo need the C library headers and
  a system linker to build programs.
- App Center understands the manifest features these need: several archives
  per download (Rust), `zip` and `tar.xz` archives, single-file `phar`
  packages (Composer), and `env`/`pathDirs` hints (JAVA_HOME,
  LD_LIBRARY_PATH) for the install checks. Package icons are shown on the
  cards.
- `rast package …` (validate, write and smoke-test a third-party
  `rast-package.json`) and `rast catalog …` (the official catalog's
  discover/verify/build/sign pipeline) commands, used by the
  rast-packages and rast-package-template repositories.

### Fixed

- **PHP can be installed and updated from App Center again.** The current PHP
  builds in the catalog use a manifest field 0.9.7 did not know, so App
  Center showed no PHP version at all.
- The Gradle install check failed on every server: Java ignores `HOME`, so
  Gradle tried to write to the service account's real home folder, which the
  check sandbox does not allow.
- Composer (and other phar tools) failed when started through App Center's
  command link ("Could not open input file"): the generated wrapper looked
  for the phar next to the link instead of next to itself.
- Sandbox shells could not run programs from `/tmp` (it was mounted
  `noexec`), which broke `go run` and similar tools. Sandboxes restart with
  the new settings on their next use.
- A failed install check now shows the program's own error line instead of
  only its first output line (often a banner).
- Catalog pipeline: the PHP builds for both processors were uploaded under
  one file name, so one replaced the other and publishing failed ("published
  bytes differ from the manifest"); and the PHP builder container got no
  GitHub token, so its downloads hit GitHub's rate limit (HTTP 403).

## [0.9.7] - 2026-11-26

### Added

- **Terminal for accounts that are not administrators, in their own
  sandbox.** Allow *Terminal* in a group's (or one account's) application
  rules and its members get shells in a Docker container of their own: only
  their home folder (at `/home/<name>`, files show up in File Station), Ubuntu
  tools (git, python3, nano, vim, tmux, …) and App Center's runtimes
  read-only, **no network**, no privileges, a read-only system, and limits of
  1 GB memory, 2 CPUs and 512 processes. Shells keep running across reloads
  like administrators' root shells. The first sandbox builds the image on the
  server (a few minutes; Terminal shows "Setting up Terminal"). The container
  is removed after 15 minutes without a shell or when the account loses
  access; the home folder stays. Administrators still get root shells. See
  [docs/TERMINAL.md](docs/TERMINAL.md).

### Security

- **File Station refuses special files** (pipes, sockets) when opening,
  downloading or copying, instead of waiting forever on a pipe.
- **Opening the first sandbox closes the storage folders** (`homes`,
  `shared`) to other accounts on the server (`0750`), since files made in a
  sandbox belong to the RAST service account.
- Every minute the server ends root shells of accounts that are no longer
  active administrators and sandbox shells of accounts that lost Terminal.

## [0.9.6] - 2026-11-26

### Added

- **Terminal: root shells on the server for administrators**, in the browser,
  with a tab per shell. Shells keep running when the window closes, the page
  reloads or the network drops; opening Terminal again shows them with their
  recent output. A shell opened in another window moves there (the first
  window can take it back); closing a tab ends the shell, and asks first when a
  program is still running in it. It is **off until the server owner runs
  `sudo rast terminal enable`** (which installs `rast-terminal.service`, a
  small root helper the web server reaches over a socket only its own account
  may use); `sudo rast terminal disable` removes it, and `rast doctor` shows
  it. Only administrators can open it: no group rule can grant it, and an
  administrator's shells end when the account becomes a user or is
  deactivated. Opening and closing shells is recorded in Activity Logs. See
  [docs/TERMINAL.md](docs/TERMINAL.md).

### Fixed

- **After an update the loading screen could use the previous version's
  start-up script for hours** (browsers and Cloudflare cached
  `/boot-splash.js`), so an uploaded wallpaper showed as a plain colour there
  after 0.9.5. The page now loads it under an address that changes with its
  contents.

## [0.9.5] - 2026-11-26

### Added

- **Tap ⌘ Cmd (Mac) or the Windows key (Windows) to open or close the start
  menu**, like on the computer's own desktop. It opens when the key is released
  without any other key, click or scroll in between, so shortcuts such as ⌘C,
  ⌘V or ⌘⇧4 no longer open it (until now it opened as soon as the key went
  down, on every such shortcut). The start button's tooltip, the start menu and
  *Keyboard shortcuts* show the key for your computer. Windows also opens its
  own Start menu for that key; a web page cannot prevent that outside full
  screen. Ctrl+Space keeps working everywhere.

### Changed

- **The sign-in screen and the loading screen show the last account's
  wallpaper** on this browser, also after signing out (like a lock screen), and
  uploaded wallpapers too: the browser keeps a reduced copy (JPEG, at most
  1920×1200), because an upload is only served to its owner. Until now signing
  out went back to the default wallpaper, and the sign-in screen always showed
  it. Anyone who uses that browser afterwards sees the wallpaper; the next
  account to sign in replaces it with its own.

## [0.9.4] - 2026-11-25

### Fixed

- **Desktop widgets and icons no longer cover each other** when the browser
  window gets smaller (or the Scale bigger). Icons keep their places; a widget
  whose place is taken moves to the nearest free spot and goes back when there
  is room again. If there is no free space at all it is hidden until there is,
  and the Widgets dialog says so ("No room").
- **Dragging never drops a widget or an icon on top of another.** A dragged
  widget lands in the nearest free spot (a dashed outline shows where while
  dragging); an icon dragged onto a widget lands in the nearest free cell. Newly
  added widgets and apps also go to free space, and adding a widget when there
  is none explains how to make room.
- **The loading screen shows your own wallpaper** instead of the default one.
  The browser keeps a small copy of the signed-in account's saved wallpaper
  (updated whenever the server confirms it, removed on sign-out) and a tiny
  script in the page applies it before the app loads. The first load after
  updating still shows the default once.

## [0.9.3] - 2026-11-25

### Added

- **Display settings: a desktop resolution and scale like a real OS.** Browser
  zoom (50–150 % and beyond) no longer changes the desktop's layout: the
  desktop's resolution is the browser window in device pixels, so it follows
  the window when it is resized (like Synology DSM) but not when the page is
  zoomed. Choose a **Scale** (75–300 %) under right-click on the desktop →
  *Display settings…* or Start → *Display settings…*; it applies at once and is
  kept per device and screen. The first scale on each screen is what the page
  looked like until now, so nothing changes until you pick another one.

### Changed

- The shell's breakpoints (phone layout, taskbar, sign-in) follow the desktop's
  size instead of the browser viewport, and pointer positions are converted to
  desktop pixels, so dragging windows, icons and widgets and opening menus stay
  under the pointer at any zoom or scale.

### Known limitations

- Mouse selection in the Docker container terminal (xterm.js) can be offset
  when the scale differs from the screen's own (or the page is zoomed);
  keyboard input is unaffected.
- Firefox changes `screen.width` with page zoom, so there the layout still
  follows browser zoom as before.

## [0.9.2] - 2026-11-25

RAST continues from 0.9.1. The 0.10.0–0.18.3 line (Linux desktop apps, roles,
Terminal, the root file system in File Station and the rest) is withdrawn: its
code is no longer on `main` and its tags and releases were deleted, so version
numbers from 0.10.0 on will be used again for new work. The code is 0.9.1
(commit `365f0a0`) plus the security update below.

### Security

- `url` 2.5.9 (with `form_urlencoded` 1.2.3) fixes RUSTSEC-2026-0592, a stack
  overflow in `Url::origin()` on nested `blob:` URLs.

### Upgrade notes

- **Only update from 0.9.x.** The database schema stays at v9. A server that
  ran 0.10.0 or later (schema v10 or newer) refuses to start with
  `migration N was previously applied but is missing`. Stop `rast.service` and
  restore a backup made before 0.10.0 first
  (`sudo -u rast rast restore --from <archive> --yes`). Anything created after
  that backup is lost, so take a fresh backup before restoring.
- `/etc/rast/rast.toml` must only contain 0.9.x keys. The configuration rejects
  unknown keys, so `native_*`, `linux_*` and `terminal_*` settings stop the
  server from starting. Restore the configuration from the same backup.
- The update does not remove what Linux apps left on such a host:
  `rast-native.service`, `rast-linux.slice`, `/etc/tmpfiles.d/rast-native.conf`,
  the `inet rast_native` nftables table, the `rast-u<id>` accounts,
  `/var/lib/rast/linux-apps`, `/var/lib/rast/linux-users` and the
  `rast-linux*` Docker images. Remove them by hand.

## [0.9.1] - 2026-11-12

Fixes "Could not list images" after updating to 0.9.0: `rast update` now
restarts the Docker helper too and RAST reports a helper that runs an older
version. Also a preview of RAST on macOS (built from source; the release
binaries stay Linux-only) and a symlink fix for aarch64 Linux. No database
migration (schema stays v9).

### Added

- **macOS preview.** RAST builds and runs on Apple Silicon Macs from source.
  `scripts/run-local.sh` starts it as your user, with everything in one
  folder and the web desktop on `127.0.0.1` only. On the first run it prints a
  setup token. With Docker Desktop running, the Docker app works too. CI now
  lints, tests and starts RAST on macOS (see docs/COMPATIBILITY.md).

### Changed

- Package version checks need Linux (seccomp and Landlock). On other systems
  RAST refuses to run them instead of running package code unconfined, so the
  App Center installs no packages there.

### Fixed

- **Docker: "Could not list images" after updating to 0.9.0.** `rast update`
  restarted only `rast.service`, so the Docker helper (`rast-worker.service`)
  kept running the old binary. That binary did not know the image and volume
  actions and answered with a reply the server could not match ("worker
  response id does not match the request"). The updater now restarts the
  helper too. The helper reports its RAST version: `rast doctor` and the
  Docker app say when it needs a restart. A request the helper cannot read
  now gets a reason instead of the id error.
- On aarch64 Linux, File Station now refuses symlinks when it opens a file
  (downloads, copies, wallpapers). The `O_NOFOLLOW` value was hard-coded for
  x86_64, and on aarch64 that value means `O_LARGEFILE`. The inode check after
  opening already stopped symlink swaps there.

## [0.9.0] - 2026-11-12

Docker works like Docker Desktop: every container with logs, configuration,
live usage and a terminal; images (pull, run, clean up) and volumes. Package
Center is now App Center and Container Manager is now Docker. No database
migration (schema stays v9).

### Added

- **Docker works like Docker Desktop.** A sidebar with Containers, Images and
  Volumes. Containers lists every container on the server, grouped by Compose
  project (RAST apps first), with status, CPU, memory, port links and
  start/stop/restart. Each container has a page with live logs (search, follow,
  stderr marked), its configuration (environment values hidden until shown)
  and live usage charts.
- Images: list with size and usage, pull from Docker Hub or a registry (runs as
  a background job), delete unused images, and clean up untagged ones.
- **Run an image.** The Run button on an image opens a short form: name, the
  ports to publish (prefilled with free host ports), volumes for the image's
  data folders and environment variables. RAST turns it into a Compose file
  and runs it as a normal app, so it can be stopped, redeployed and backed up.
  Environment values stay out of the Compose file (secrets stay encrypted).
- Volumes: list with the containers using each one; delete unused volumes
  after typing the name.
- **Terminal into containers.** A Terminal tab on the container page opens a
  shell (bash, or sh) in the running container, with colours, resizing,
  Ctrl+C and copy (Ctrl+Shift+C). Terminals are refused for containers that
  would give access to the server itself (privileged, host processes or
  network, devices, extra capabilities, system folders or the Docker socket
  mounted), and the page says why. Openings are audited; signing out closes
  open terminals, and a terminal idle for 60 minutes closes itself.
- Containers RAST does not manage can be deleted (type the name to confirm;
  their volumes always stay) or turned into a RAST app from their menu.
  Containers and volumes of a RAST app stay managed through the app.
- New admin-only endpoints under `/api/docker/containers/{id}` (including the
  `/terminal` WebSocket), `/api/docker/images*`, `/api/docker/volumes*` and
  `/api/docker/stats`, backed by new whitelisted worker operations; every
  change is audited.

### Changed

- Package Center is now called **App Center**, and Container Manager is now
  called **Docker**. Only the displayed names change: app ids (`packages`,
  `applications`), API paths, group rules, desktop layouts and pins stay.
- Starting, stopping and restarting a RAST app no longer asks for
  confirmation (like containers); redeploy and delete still do.

## [0.8.0] - 2026-11-12

Movable and removable desktop icons, a new Applications folder, and RAST's
own apps in Package Center (Container Manager and Backup Center can be
uninstalled). Database migration to schema v9.

### Added

- **Movable desktop icons.** Drag an icon to any spot on the desktop; it
  snaps to a grid, and dropping it on another icon swaps the two. Drop an icon
  on the taskbar to pin it. Alt+arrow keys move the selected icon one cell.
- **Remove from desktop.** Right-click an icon (or press Delete) to take it
  off the desktop, with Undo. The desktop menu has **Reset icon layout**.
  Each account keeps its own layout (`desktopIcons` in `/api/appearance`).
- **Applications folder.** A new desktop app, **Applications**, lists every
  app the account may open, with search. Drag an app from it to the desktop
  or taskbar, or use its menu to add or remove the desktop icon and taskbar
  pin.
- **Apps in Package Center.** Package Center lists RAST's own apps next to
  the runtimes. Built-in apps (File Station, Control Panel, Package Center,
  Applications, Resource Monitor, Activity Logs) are always installed.
  Container Manager and Backup Center can be uninstalled and installed again
  (`POST /api/packages/apps/{id}/install`,
  `DELETE /api/packages/apps/{id}?confirm={id}`, audited as
  `package.app_install` / `package.app_uninstall`). Uninstalling hides the app
  and closes its API for every account, administrators included. Its data
  stays: containers keep running and scheduled backups keep their schedule.

### Changed

- The Docker app is now called **Container Manager**. Its app id
  (`applications`), API paths and group rules are unchanged.
- `GET /api/auth/me` reports `installed` for each app. An uninstalled app is
  hidden from the desktop, start menu and taskbar, and its open windows close.

### Migration

- Schema version 9 adds `user_appearance.desktop_icons`. An older binary
  refuses to start on this database; restore the pre-update backup to go back.

## [0.7.0] - 2026-11-12

Uninstall and Cancel in Package Center, optional system-wide defaults for
`sudo` and services, and Package Center management for granted groups. No
database migration (schema stays v8).

### Added

- Package Center: **Uninstall** on a package page removes every installed
  version and its commands (`DELETE /api/packages/{id}?confirm={id}`, audited
  as `package.uninstall`); the system's own runtime is used again.
- Package Center: **Cancel** next to the progress bar (tile and package page)
  stops an install or update while it downloads, extracts or runs its checks;
  nothing is changed. From "Moving into place" the install finishes.
- `packages_system_wide` (off by default): the official defaults are also
  linked into `/usr/local/bin`, so `sudo`, systemd services and scripts run
  the version chosen in Package Center, not only login shells. A root systemd
  path unit (`rast-packages-links.path`, installed by `sudo rast packages path
  sync`) keeps the links current; apt files are never changed and a manual
  install is moved aside and put back. New `rast packages path links`.

### Changed

- A group granted Package Center now manages packages (install, update,
  default, remove, uninstall, cancel, consumers) instead of only viewing;
  approving a new GitHub source stays administrator-only. Package job events
  reach every account allowed to open Package Center.

### Fixed

- Any RAST command or a restart reset the data directory to `0750`, so other
  users lost access to the Package Center runtimes until the next
  `rast packages path sync`.
- Queued package jobs showed no progress bar after a reload.

## [0.6.1] - 2026-11-12

A calmer Package Center, and the package catalog is checked after every
start. No database migration (schema stays v8).

### Changed

- Package Center has a calmer layout. Packages are shown as tiles: a large
  icon, the name, one version line and one button (**Install**, **Update**,
  or **Installed**). Clicking a tile opens the package page. The page has the
  status, one main button with a menu for the other actions, the
  description, an *Other information* grid and the versions on the server
  with **Make default** and **Remove**. Paths, checks, consumers and job
  history are folded away. Catalog, server and terminal PATH details moved
  to **Settings**. The refresh button in the toolbar checks for updates.
- When the catalog this server has lists no versions, Package Center says so
  and offers **Check for updates**, instead of showing packages without an
  install button.

### Fixed

- RAST checks the package catalog shortly after every start. Before, a
  restart (for example `rast update`) kept the cached catalog until the check
  interval (6 hours by default) ran out, so new versions did not appear.

## [0.6.0] - 2026-11-12

Package Center works with the runtimes the server already has and puts its
versions on the terminal PATH. No database migration (schema stays v8).
After updating from 0.5.0, run `sudo rast packages path sync` once: the 0.5.0
updater does not know this step (later updates run it themselves).

### Added

- Package Center lists the runtimes the server already has (for example PHP
  and Python from apt, or Node.js installed by hand) as installed *System*
  versions. It reads each version by running the command, confined, and names
  the apt package. When the signed catalog has a newer version of the same
  release line, the card offers **Update**. The update installs the new
  version next to the system one, which stays untouched, so services such as
  PHP-FPM keep working. **Use the system version** switches back.
- Package Center versions work in a terminal. `/etc/profile.d/rast-packages.sh`
  puts the default of each package first on every login shell's PATH, and the
  installed runtimes are readable by all users. The data directory gets only
  the traverse bit for others; the database, keys and backups stay private.
  Controlled by `packages_shell_path` (default on). `sudo rast packages path
  sync` applies it, and the installer and `rast update` run that command.
- The official catalog tracks Node.js 22 (maintenance LTS).

### Fixed

- A failed package catalog check is now logged and retried after 5, 10, 20,
  40… minutes (capped at the check interval) instead of waiting a full interval,
  so a catalog published after RAST started is picked up within minutes.

## [0.5.0] - 2026-11-11

Package Center: verified runtimes installed side by side. Upgrade with a
database backup: migration `0008` (schema v8) is not reversible by an older
binary. Package Center needs the signed catalog published by
[Enricko/rast-packages](https://github.com/Enricko/rast-packages); until it
exists the application reports that the catalog could not be verified. See
[docs/package-center-handoff.md](docs/package-center-handoff.md).

### Added

- **Package Center** (administrators; a group `allow` grant gives read-only
  access): install **Python, PHP CLI, Go and Node.js** from a signed catalog,
  several versions side by side under `<data_dir>/packages/runtimes/<id>/<version>/`,
  with a selectable RAST default (`runtimes/<id>/current` and shims in
  `packages/bin/`). RAST never changes the system `PATH` or the operating
  system's own runtimes.
- Staged installs: download over HTTPS from the catalog's allowed hosts, size
  and SHA-256 check, safe extraction (no absolute paths, `..`, devices or
  escaping links), version checks before and after the move; a failed install
  or update leaves the installed versions untouched.
- Updates install next to the current version and keep it for rollback
  (*Make default*). *New upstream version detected* (still being verified by
  the catalog workflow) is distinguished from *Update ready to install*.
  Automatic checks (`packages_check_interval_minutes`, default 6 h) plus
  *Check updates*; a failed check marks the catalog stale and keeps the last
  verified one.
- Catalog security: Ed25519 signature, anti-rollback by sequence (also for
  the cached copy), expiry (an expired catalog is refused and drives no
  installs); extra keys for your own mirror (`packages_catalog_keys`).
- Archive limits: GNU long-name/PAX records over 64 KiB are refused before
  they are read into memory, and downloads and extraction must leave 512 MiB
  of free disk space. Reinstalling a version keeps the old files until the new
  ones are recorded (restored after a crash); a failed *Make default* is
  rolled back.
- Consumers: record what uses a runtime, follow the default or pin a version;
  pinned and default versions cannot be removed; removal requires typing the
  version.
- **Install from GitHub**: inspect a repository or release link, review the
  preview, approve the source and install. Imports are pinned to the inspected
  release and digests, bound to one repository and publisher (checked again
  when the install starts and when it is recorded), cannot take an official
  package id or command name, and are validated like official packages.
  Importing needs a verified catalog and a kernel with Landlock. Starter:
  [Enricko/rast-package-template](https://github.com/Enricko/rast-package-template).
- Version checks run in a sandbox: own process group (killed on timeout and
  after exit), seccomp (no sockets, io_uring or ptrace), Landlock (read only
  the package and system libraries, write only a scratch home, no TCP), no
  core dumps, a file size limit. A third-party package still runs its author's
  code on the server; the import preview says so.
- Live job progress and live catalog/package updates in every open window;
  every action is audited (`package.*`).
- API: `/api/packages…` (see [docs/API.md](docs/API.md)); manifest schema
  [docs/rast-package.schema.json](docs/rast-package.schema.json).
- Configuration: `packages_catalog_url`, `packages_catalog_keys`,
  `packages_check_interval_minutes`, `packages_github_token`
  (`RAST_PACKAGES_*`).

### Fixed

- Relative times no longer read "0 min ago" between 45 and 59 seconds.

## [0.4.1] - 2026-11-11

Taskbar and widget defaults, and a complete Add user dialog. Upgrade with a
database backup: migration `0007` is not reversible by an older binary (see
"Upgrade and rollback").

### Added

- **Add user** sets up the whole account at once: username, display name,
  role, quota, initial password, whether the account is active, whether the
  password must be changed at the first sign-in (on by default), group
  membership (searchable picker), and direct shared-folder and application
  rules. Section headers count the selected groups and rules; choosing the
  Administrator role explains that administrators always have full access.
- `POST /api/users` accepts `active`, `mustChangePassword`, `groupIds`,
  `folderRules` and `appRules`. They are validated before anything is written
  and saved in the account's transaction, so an invalid choice creates no
  account and a failure never leaves a half-configured one.

### Changed

- **Taskbar**: pinned applications keep their place. Opening a pinned
  application shows its window in the pinned slot instead of moving it to the
  end; windows of unpinned applications follow the pins in opening order.
- **Taskbar pins are saved per account** (`taskbarPins` in
  `GET`/`PUT /api/appearance`) instead of per browser, so they follow the
  account to any browser and are no longer shared by accounts using the same
  browser. Every account starts with File Station, Resource Monitor and
  Control Panel pinned and can pin or unpin any application.
- **Default widgets**: accounts that never set up widgets see System Health and
  CPU & Memory (when they may use Resource Monitor). Changing or removing them
  saves the account's own layout; removing both is remembered.
- Widgets keep a small margin from the screen edges and the taskbar.
- Taskbar buttons show the application's name only ("Control Panel", not
  "Control Panel — Profile"); the full window title remains in the tooltip.

### Fixed

- A storage quota of 0 (unlimited) was rejected with "Must be greater than
  zero" in Add user, in Edit user (so an unlimited account's changes could not
  be saved) and in Settings → default quota, although each field says 0 means
  unlimited.
- The Add user and Edit user dialogs showed their fields in one column at any
  size; they now use two columns and stack only when the dialog is narrow.
  Rule selects are wide enough for "Read & Write".
- `rast update` reported `database migration failed: migration N was
  previously applied but is missing` after a successful update that added a
  migration: the previous binary opened the database with its own migrations
  to report the schema. It now reads the recorded schema version without
  migrating. (An update *from* 0.4.0 still runs the 0.4.0 updater and can show
  the message once; verify with `rast doctor`.)

### Upgrade and rollback

- Migration `0007_desktop_defaults.sql` adds `user_appearance.widgets_customized`
  (accounts that already saved widgets count as customised) and
  `user_appearance.taskbar_pins` (default `["files","monitor","controlpanel"]`).
  Pins previously kept in a browser's local storage are not imported.
- Migrations are forward-only: the 0.4.0 binary refuses to start on a
  schema-v7 database. Roll back by stopping the service, restoring the
  pre-upgrade database backup and then installing 0.4.0. See
  `docs/OPERATIONS.md`.

## [0.4.0] - 2026-11-11

Desktop reliability: live shared-folder updates across accounts, desktop
resource widgets, per-account appearance that cannot be overwritten, and
layouts that follow the window size. Upgrade with a database backup: migration
`0006` is not reversible by an older binary (see "Upgrade and rollback").

### Security

- **Private wallpapers** were cached by the browser for a year
  (`max-age=31536000, immutable`), so the next account signing in to the same
  browser could see the previous account's uploaded wallpaper. Uploads are now
  served `private, no-cache` and revalidated with the current session; other
  accounts get `404`.
- **Access-decision cache**: a decision read just before a policy change could
  be cached as current and keep a revoked grant working until the next change.
  Decisions now carry the policy generation observed before their rules were
  read.

### Added

- **Desktop widgets** (right-click the desktop → Widgets…): System Health,
  CPU & Memory, Storage and Network. They use the Resource Monitor data and
  access check, show loading/live/stale/unavailable/no-access/error states,
  can be dragged or moved with the arrow keys, and their layout is saved per
  account (`widgets` in `GET`/`PUT /api/appearance`).

### Fixed

- Shared-folder changes (upload, rename, move, copy, delete) now reach every
  account that can read the folder, including administrators, without a
  reload; the event stream survives server restarts (fresh cursor per
  connection) and restarts no longer hang on open streams.
- A failed appearance load, implicit saves, late responses after an account
  switch or concurrent partial saves could overwrite an account's theme,
  accent or wallpaper. Saves are now explicit and partial, scoped to the
  account and serialised on the server.
- Taskbar: labels were unreadable on hover (a pinned app took the page text
  colour) and the accent never reached the taskbar; it now follows the
  selected mode and accent in every state with themed tooltips.
- Appearance: disabled Save/Discard looked hovered; disabled buttons are now
  flat and neutral, Save is the primary action, and saving keeps focus.
- Narrow windows on wide screens kept desktop layouts (words broke into single
  letters, values were clipped). Window and dialog contents now respond to
  their own size; the Control Panel uses an icon rail in narrow windows.

### Upgrade and rollback

- Migration `0006_appearance_widgets.sql` adds `user_appearance.widgets`
  (JSON array, default `[]`); existing accounts start without widgets.
- Migrations are forward-only: the 0.3.0 binary refuses to start on a
  schema-v6 database. Roll back by stopping the service, restoring the
  pre-upgrade database backup and then installing 0.3.0. See
  `docs/OPERATIONS.md`.

## [0.3.0] - 2026-11-11

Security audit and hardening of the v0.2.0 access policy, plus usability work
for large installations. Upgrade with a database backup: migration `0005` is
not reversible by an older binary (see "Upgrade and rollback").

### Security

- **Backup Center**: archive downloads and the restore guide are
  administrator-only. A read-only Backup Center grant previously allowed
  downloading archives that contain the account database, the server master
  key and (with the users scope) every user's files. Read-only viewers now see
  status metadata only (`downloadable: false`); downloads are audited.
- **Applications**: read-only grants no longer receive environment values,
  container logs (REST or live stream), deployment-history details or Docker
  reasons with host paths; they get `envCount`/`secretCount` and status.
- **Shared-folder rules** reference the stable share id instead of the display
  name (migration `0005`). Renames no longer rewrite rules (the previous
  rewrite could silently drop a conflicting rule); deleting a share cascades.
- **No implicit owner access**: v0.2.0 granted full access to a shared
  folder's creator when no rule applied, so a demoted former administrator kept
  it. Access now comes only from rules or legacy memberships (as in v0.1.x).
- **Resource Monitor** container names/ids are limited to administrators and
  accounts allowed to use Applications (REST and live samples, re-evaluated per
  sample); overlay/container-runtime mounts are hidden from the disk list.
- **Live log streams** revalidate the session and administrator status before
  every poll and end on revocation, demotion or deactivation.
- **Forced password changes** are enforced by the server, not only the UI.
- **Release provenance**: binaries and `SHA256SUMS` carry GitHub/Sigstore
  build-provenance attestations, verified in the release workflow; both
  architectures are smoke-tested at runtime on native runners; the installer
  can enforce provenance with `--verify-attestation`.

### Added

- Paginated, server-searched member pickers that keep selections across
  searches and pages and show deactivated members for review/removal
  (`GET /api/groups/{id}/members`, `GET /api/users?active=`).
- Effective Access search, level filter and pagination with conflict
  explanations from the evaluator; group-deletion impact preview per member
  (`GET /api/groups/{id}/impact`).
- Clearer separation of Group Membership, Direct Overrides and Effective Access
  in the editors.

### Fixed

- Restore guide extracted user files into `/`; it now restores into the
  storage roots. `rast restore` and `rast serve` use a data-directory lock
  (`rast.lock`) instead of `systemctl is-active rast.service`, so a restore can
  never replace the database under a live server, and two servers cannot share
  a data directory.
- Failed saves (e.g. duplicate group name) were silently swallowed by the
  Control Panel save workflow; the server message now stays visible.
- Account search ignored one- and two-character queries.
- Effective Access labelled folders without any grant as "legacy membership".
- Text contrast: light `--text-faint` and disabled primary buttons were below
  WCAG AA; all shared tokens and control states now meet 4.5:1 for small text
  in light and dark themes with every accent preset.

### Upgrade and rollback

- Migration `0005_share_rule_ids.sql` rebuilds the two folder-rule tables keyed
  by share id. Effective permissions are identical before and after for every
  (account, folder); rules whose share no longer existed (they had no effect)
  are dropped and counted in `settings` (`migration.0005.orphaned_rules`,
  `migration.0005.conflicts`).
- Migrations are forward-only: an older binary refuses to start on a newer
  database. Roll back by stopping the service, restoring the pre-upgrade
  database backup and then installing the older binary. Binaries older than
  0.2.0 do not evaluate group rules at all, so rolling back below 0.2.0 widens
  access. See `docs/OPERATIONS.md`.

## [0.2.0] - 2026-11-11

NAS-style **Users & Groups** with an enforced access policy.

### Added

- Control Panel → **Users & Groups**: Users tab (search, group membership chips,
  direct overrides, Effective Access explanation) and Groups tab (create,
  search, edit, delete groups with General / Members / Shared Folders /
  Applications sections and a single save action). Deleting a group reports how
  many users and rules it affects and keeps users, shared folders and files.
- Group policy for shared folders (`Inherit`, `No Access`, `Read Only`,
  `Read & Write`) and applications (`Inherit`, `No Access`, `Allow`) for File
  Station, Applications, Resource Monitor, Backup Center, Activity Logs and
  Control Panel. Ten catalogued app ids; group grants for Applications/Backup are
  read-only, and management/deployment actions stay administrator-only.
- One permission evaluator used by API enforcement, storage, SSE filtering, the
  launcher permissions in `/api/auth/me` and the Effective Access view:
  explicit No Access wins, otherwise strongest grant, otherwise the legacy
  `share_members` ACL/owner fallback (so upgrades preserve effective access).
  Personal homes keep ownership rules; admins bypass folder policy.
- Per-user direct rules (explicit grant/deny) for conflict handling, provenance
  in Effective Access ("read through Project Viewers, write through Project
  Editors"), and live `group.changed`/`access.changed` events (open windows,
  launcher and sessions reauthorize without a refresh).
- Audit events for group/membership/rule changes and the last-active-admin
  safeguard now runs inside the same SQLite transaction as account/role
  changes.

### Changed

- File Station, search, previews, downloads and mutations now resolve shared
  folders through the evaluator; background copy/move/delete jobs re-check
  permissions when they start.
- Applications/Backup read endpoints accept administrators or read-only group
  grants; mutations remain admin-only.
- SSE subscriptions are filtered by the current application policy.

### Database

- Additive migration `0004_groups.sql` (new tables/indexes only); legacy ACL
  rows and appearance data are preserved. Production upgrades take a database
  backup before applying the migration.

## [0.1.8] - 2026-11-11

Follow-up layout polish from screenshot review.

### Fixed

- File Station footer item counter no longer truncates to “6 ite…” next to the
  pager (it keeps its intrinsic width).

## [0.1.7] - 2026-11-11

Follow-up polish found while capturing the release screenshots.

### Fixed

- **File Station toolbar and pagination layout regressed under the new form
  system.** The canonical `.input`/`.select` rules set `width: 100%`, which also
  captured toolbar search fields and the page-size selector: the search box
  wrapped onto its own row, view toggles dropped below it and the pager summary
  was squeezed to “3 ite…”. Toolbar-scoped fields now keep their intrinsic
  width, File Station search is a fixed flexible column and the pagination
  selector keeps its natural width. Same guard covers the logs/control-panel/
  user toolbars.
- **File Station footer counter was truncated** (“6 ite…”) next to the pager;
  the selection counter no longer shrinks below its content.
- **`rast version | head -n 1` could panic with a broken pipe** (exit 134) on
  slower release runners, failing the aarch64 release job. The banner is now
  written once and stdout errors are ignored, so shell pipelines are safe.

## [0.1.6] - 2026-11-11

A coherence and live-updates release: one control system, ten accent presets and
automatic synchronization for every window.

### Added

- **Ten accent presets** (Ocean Blue, Forest Green, Teal, Sage, Amber,
  Terracotta, Rose, Plum, Indigo, Graphite) with coordinated light/dark values,
  readable foregrounds, hover/pressed/focus/selection tokens and a small live
  preview. Available in Control Panel → Appearance and the desktop Personalize
  dialog; Ocean Blue is the default and settings persist per user.
- **Shared realtime layer**: one authenticated SSE connection per browser tab
  with sequence numbers, gap detection, heartbeats, exponential backoff with
  jitter, online/visibility/wake handling and `resync` snapshots. A
  subtle Live/Reconnecting/Offline indicator shows the real state and last
  successful update.
- **Live data everywhere**: File Station (own operations and external filesystem
  changes via a bounded watcher, quota/usage), Applications (deployment
  progress, container state, bounded live log stream), Resource Monitor,
  Backup Center (queued/running/completed/failed jobs and history), Activity
  Logs (new audit events), Control Panel (users, settings, shares, components)
  and the desktop (notifications, appearance).
- **Cross-session appearance sync**: changes saved in one session are applied in
  the user's other sessions; a session editing appearance gets a conflict
  notice instead of losing its draft.
- Server-side event authorization: scoped events (`user`, `admin`, `users`,
  broadcast), per-connection session revalidation (expiry, revocation,
  deactivation, role change), and no credentials in event URLs.

### Changed

- **One control system** (`styles/controls.css` + `styles/tokens.css`): shared
  default/hover/pressed/selected/focus-visible/disabled/loading states for
  buttons, icon buttons, window controls, segmented controls, inputs, selects,
  checkboxes, radios, switches, uploads, tabs, menus, context menus, tables,
  dialogs, toasts, tooltips, scrollbars and chart accents.
- **Neutral semantic light/dark palette** with solid application surfaces,
  readable text over any wallpaper, thin borders, restrained accents and soft
  shadows. Main surfaces stay neutral; status colours keep their meaning.
- **Appearance save workflow**: Save is disabled with “All changes saved” when
  the form is clean, enabled when dirty, shows Saving… and Saved states, inline
  validation and a retry path on request failure. Preview applies instantly to
  every open window; Cancel restores the saved appearance.
- Routine Refresh buttons were removed where realtime synchronization replaced
  them (File Station, Backup Center, Activity Logs, storage/components tabs);
  contextual Retry/Reconnect remains for genuine failures.
- Resource Monitor continues to use one shared backend sampler (default ~5 s);
  live updates add one SSE connection per tab instead of polling loops per menu.

### Fixed

- **Theme mode buttons no longer use browser-default styling.** The old
  hand-built Light/Dark/System buttons lacked the shared `.segment` class, so
  the browser painted its default `2px outset` border and grey fill. The mode
  and accent selectors now use the shared accessible segmented control and
  swatch components; a defensive reset prevents any unclassed button in a
  segmented group from leaking UA styles.
- Unselected theme/accent options are no longer styled as disabled; selected
  state is communicated by accent surface plus `aria-checked`.
- Legacy pastel/blue-tinted hardcoded control colours were replaced with
  semantic tokens across shell and applications, including Control Panel
  navigation, menus, tables, toasts and overlays.
- `appearance.changed` events update the user's other sessions, and audit
  events are published for authorized subscribers only.

## [0.1.5] - 2026-11-10

Appearance polish found while verifying v0.1.4 on a live deployment.

### Fixed

- **A freshly uploaded wallpaper did not appear in the Personalize dialog until
  it was reopened.** The editor refreshed its draft copy of the wallpaper list
  separately from the shared appearance service, so only the built-in gallery
  updated. The upload list now merges the service result immediately, so the new
  thumbnail is selectable (and previewed) at once.

## [0.1.4] - 2026-11-10

A visual and personalisation release: the desktop now follows a calm,
NAS-inspired visual language and every account can choose its own wallpaper and
theme, stored on the server.

### Added

- **Neutral NAS-inspired visual theme.** White windows and panels, `#F5F6F8`
  toolbars, `#DDE1E6` borders, dark neutral text (`#27313D` / `#657180`) and a
  single blue accent (`#2785D8`). The charcoal taskbar (`#303740`) keeps the
  desktop readable on any wallpaper; the light theme is now the default and the
  dark theme uses matching neutral charcoal surfaces. Oversized glows,
  decorative gradients, heavy blur and the background grid pattern are gone.
- **Original bundled nature wallpapers.** Alpine Dawn, Forest Mist, Coastal
  Calm and Desert Dusk (1920×1080 JPEG, CC0-1.0, generated for the project; see
  [docs/WALLPAPERS.md](docs/WALLPAPERS.md)).
- **Per-user appearance settings stored in SQLite.** Wallpaper source (bundled
  scene, solid colour or private upload), fit (cover/contain/center), position,
  darkening overlay and theme are saved per account and survive restarts,
  sign-out/sign-in and browser changes. See `GET/PUT /api/appearance`.
- **Personalize dialog** (right-click the desktop → *Personalize…*, start menu,
  account menu or Control Panel → **Appearance**): live preview, Apply, Cancel
  and Reset to default, with the previous look restored when cancelling.
- **Private wallpaper uploads.** JPEG/PNG/WebP up to 10 MiB, validated by
  content (magic bytes + dimensions) and served only to the owner with
  immutable private caching; server-generated identifiers, per-user storage and
  ownership checks on read/delete. Limits: 20 images / 100 MiB per account.
- **Coloured application icons** with one consistent icon language: amber folder
  for File Station, blue grid for Applications, teal monitor, warm orange for
  Backup Center, slate gear for Control Panel and a document for Activity Logs.
- Documentation screenshots under `docs/screenshots/`.

### Changed

- Theme and wallpaper settings are consolidated into one server-backed
  appearance system; the previous browser-only wallpaper picker and the
  duplicate Appearance card in Profile are gone.
- Desktop icon labels wrap between words instead of truncating mid-word, and
  the "No applications open" card is smaller, calmer and no longer dominates
  the wallpaper.
- `GET /api/bootstrap` now reports whether the session cookie is valid, so a
  signed-out boot no longer probes a protected endpoint (and no longer logs a
  spurious 401 in the browser console).
- Additive database migration `0002_appearance.sql` (new tables only); existing
  installations upgrade automatically on start.

### Fixed

- Personalisation cache is cleared on sign-out and session expiry so a previous
  account's wallpaper never appears for the next user on a shared browser.

## [0.1.3] - 2026-11-10

Self-update fix found by running the real update flow on a live installation.

### Fixed

- **`rast update` failed with `downloaded binary is not executable`.** The
  release asset is downloaded to a temporary directory with mode `0644`; the
  version self-check and the atomic installation step then tried to execute it.
  The artifact is now made executable (`0755`) immediately after its checksum is
  verified, before it is probed or installed.

## [0.1.2] - 2026-11-10

Deployment fix found while verifying managed application deployment on a real
installation. No schema or API changes.

### Fixed

- **Managed applications could not be deployed when the privileged worker ran as
  its own service account.** The Applications API wrote `compose.yaml`/`.env`
  with owner-only permissions (`0600`) and the app directory `0700`, but the
  Docker worker runs as `rast-worker` (group `rast`) and therefore could not read
  the definitions; validation failed with `application '<slug>' has no
  compose.yaml`. Definitions are now written `0640` inside a `0750` directory so
  the worker can validate and deploy them without granting write access.
  (Deploying on the same account as the web server — the earlier verification
  setup — accidentally hid this.)

## [0.1.1] - 2026-11-10

Maintenance release: two production-deployment fixes found while verifying the
v0.1.0 installation on a real host. No schema, API or data changes.

### Fixed

- **`rast update` ownership of pre-update backups.** Because the update command
  runs as root, the database snapshot (and any SQLite sidecar files it touched)
  could end up owned by root inside the service data directory. They are now
  handed back to the account that owns the data directory, so retention pruning
  and later writes by `rast.service` keep working.
- **`rast doctor` false alarms on a healthy installation.** The listen-address
  check reported a failure when the running service legitimately held the port,
  and the Docker check probed the unprivileged Docker CLI instead of the
  privileged `rast-worker.service`/socket that the web server actually uses.
  Both checks now describe the real state (and `doctor` exits 0 on a healthy
  deployment).

## [0.1.0] - 2026-11-10

Initial public release. RAST replaces a pile of ad-hoc scripts and web tools
with one self-hosted binary: a desktop-like web UI, a REST API, a CLI and
hardened systemd units for a home or small-office Linux server. Includes the
File Station, Applications (Docker Compose), Resource Monitor, Control Panel,
Backup Center and Activity Logs apps, all backed by the same SQLite database
and embedded frontend — no runtime Node.js, database server or external web
server required.

### Added

- **Single binary distribution.** Axum HTTP server, SQLite metadata store and
  the built frontend (TypeScript + Vite, embedded via `rust-embed` with a strict
  CSP) in one `rast` executable for Linux x86_64 and aarch64, plus hardened
  `rast.service` and `rast-worker.service` systemd units.
- **CLI**: `rast serve [--bind]`, `rast status [--json]`, `rast doctor`,
  `rast user create-admin`, `rast user list`, `rast user reset-password`,
  `rast setup-token`, `rast backup [--scope …] [--out DIR] [--note TEXT]`,
  `rast restore --from FILE [--dry-run] [--yes]`, `rast update [--version X]
  [--check]`, `rast version`, and the internal `rast worker`.
- **Authentication and accounts**: Argon2id password hashing (19 MiB, 2
  iterations, 1 lane), password policy (minimum 10 characters), opaque
  server-side sessions stored only as SHA-256 hashes with sliding expiry and a
  30-day absolute cap, per-session revocation and "sign out everywhere", CSRF
  tokens bound to the session, `HttpOnly`/`SameSite=Lax` cookies with automatic
  `Secure` when `public_url` is HTTPS, login rate limiting (per IP and per
  account), persistent lockout after repeated failures, no default credentials
  and no public registration. First administrator via CLI or a one-shot
  `rast setup-token` (60 minutes, single use).
- **File Station**: home and shared-folder roots with breadcrumbs, list/grid
  views, sorting, pagination and bounded search; streaming uploads (single
  request and resumable chunked upload via init/chunk/complete) and streaming
  downloads with `Range` support; basic operations (mkdir, rename, copy, move,
  delete); sandboxed previews for images, text and PDF with a restrictive CSP;
  transactional quota accounting (`used`/`reserved` bytes per user, `0` =
  unlimited); recycle bin with restore, permanent delete and empty; shared
  folders with per-user `read`/`write`/`admin` ACLs; usage statistics; every
  mutation audited.
- **Applications (Docker Compose)**: deploy, start, stop, restart, redeploy,
  inspect logs and deployment history for managed apps; compose validation
  (bind mounts restricted to the app data directory, host namespaces, devices
  and privileged mode refused) and encrypted per-app environment secrets that
  are masked in API responses; detection of unmanaged containers with an
  explicit import flow (never silently adopted); delete with a deliberate
  keep-data vs remove-volumes choice. All Docker access goes through
  `rast-worker.service` over a Unix socket; the web server never touches
  `/var/run/docker.sock` and the worker runs only whitelisted
  `docker`/`docker compose` operations with structured arguments, no shell, and
  per-operation timeouts.
- **Resource Monitor**: one process-wide sampler for CPU/load, memory/swap,
  uptime, disks, network throughput and (when Docker is available) container
  stats; bounded in-memory history; live updates over Server-Sent Events with
  stale/unavailable states instead of falling over.
- **Backup Center**: self-contained `.tar.gz` archives with a checksummed
  manifest and `db` (consistent `VACUUM INTO` snapshot), `config` (including
  `secret.key`), `users` and `apps` scopes; verification, download, deletion;
  hourly/daily/weekly schedules evaluated in the server's local timezone with
  configurable retention (default schedule disabled: daily 03:00, keep 7);
  integrity-checked restore that refuses to run while the service is active and
  keeps a pre-restore copy of the database.
- **Control Panel and Activity Logs**: profile, password change, active
  sessions, theme; user management with roles and quotas (with safety checks
  around the last administrator); shared-folder management; storage and
  component health; audit-log browsing with filters, pagination, row details
  and CSV export.
- **Web desktop**: window manager, taskbar, start menu, desktop icons, light
  and dark themes, keyboard navigation and accessibility labels, responsive
  mobile layout, toasts, session-expiry handling that preserves context;
  real-time updates over SSE without unbounded DOM growth.
- **Operations**: `rast update` verifies release `SHA256SUMS`, checks the
  downloaded binary version, takes a database backup, replaces the binary
  atomically, restarts the service and rolls the binary back if health checks
  fail; migrations are compiled into the binary and applied at startup
  (forward-only), with the schema version reported by `rast status`/`doctor`.
- **Packaging and deployment**: POSIX-sh installer usable as
  `curl … | sudo sh` (architecture/OS/systemd detection, SHA-256 verification,
  optional fail-closed minisign/cosign hook, idempotent upgrades preserving
  `/etc/rast`, `/var/lib/rast` and `/srv/rast`, optional Docker worker setup,
  peer-uid restriction on the worker socket) and a safe uninstaller
  (data-preserving by default, typed confirmation for `--purge`); fully
  documented configuration template; nginx, Caddy and Cloudflare Tunnel
  examples; compatibility matrix; security policy; third-party license
  inventory; `rust-toolchain.toml` pinning the build toolchain.
- **CI/CD and testing**: `cargo fmt`, strict `cargo clippy -D warnings` and the
  full test suite (199 unit/integration tests covering safe-path escapes,
  quota races, ACL enforcement, trash restore, worker protocol validation,
  authentication flows and API end-to-end paths), frontend type-check/build
  with Node.js + npm, native x86_64/aarch64 release builds, ShellCheck/YAML and
  installer-asset sync checks, secret scanning, dependency audit reporting, and
  a tag-driven release workflow that publishes `rast-linux-x86_64`,
  `rast-linux-aarch64`, `SHA256SUMS`, `install.sh`, `uninstall.sh` and
  `rast.toml.example` with release notes extracted from this file. A
  clean-environment installer test (`scripts/test-installer-clean.sh`, 64
  checks) installs, upgrades and uninstalls RAST inside a disposable systemd
  container built from the official Ubuntu 24.04 image.

### Security

- Unprivileged HTTP server (loopback bind by default, forwarded headers trusted
  only from configured proxy CIDRs); Docker/root operations delegated to a
  separate worker account over a Unix socket (mode `0660`, group `rast`,
  optional peer-uid allowlist).
- Strict systemd sandboxing for both units: `ProtectSystem=strict` with explicit
  `ReadWritePaths`, `ProtectHome`, `PrivateTmp`, `PrivateDevices`, empty
  capability bounding sets, `NoNewPrivileges`, syscall-group filtering, memory
  limits and `UMask=0027`.
- Per-user filesystem isolation: every path resolved and canonicalised under
  the caller's root, with traversal and symlink-escape rejection before any
  filesystem call; previews of user-supplied active content are served with a
  sandboxing CSP and never execute in the application origin.
- Secrets: master key at `<data_dir>/secret.key` (0600) with derived keys for
  CSRF and AES-256-GCM encryption of application secrets at rest; session
  tokens hashed in the database; release archives verified against
  `SHA256SUMS` by both the installer and `rast update`.
- Installer and uninstaller never modify firewall, DNS, TLS or reverse-proxy
  configuration, and require explicit confirmation before deleting any data.

### Known limitations

- **Release signing is not enabled yet.** Integrity relies on HTTPS plus the
  published `SHA256SUMS`; the installer's fail-closed `RAST_REQUIRE_SIGNATURE`
  (minisign/cosign) path exists for operators who manage their own keys.
- **aarch64 is build-only.** The official `rast-linux-aarch64` binary is built
  on a native arm64 runner, but runtime testing on arm64 hardware is still
  pending; x86_64 is the tested platform. The arm64 build also needs glibc
  >= 2.39 (built on Ubuntu 24.04), while x86_64 needs glibc >= 2.35.
- **glibc + systemd only.** No musl/static build is published, and the
  installer/service units assume systemd. Other init systems are unsupported
  (the binary can run under a custom supervisor, but that is not a supported
  configuration).
- **Docker app path is not exercised against a live daemon in CI.** The worker
  protocol, path/slug/compose validation and Docker-manager error paths are
  unit-tested with a fake worker socket; a live-Docker end-to-end test is not
  part of CI (the clean-environment installer test installs the worker only
  when Docker is present).
- **Proxy request-body limits still apply.** The File Station supports chunked
  resumable uploads for environments with per-request limits (e.g. Cloudflare
  plans cap request bodies), but a proxy's per-request limit is outside RAST's
  control and the chunk size must be configured below it; direct large uploads
  are also bounded by `RAST_MAX_UPLOAD_BYTES`.
- **Not implemented yet:** two-factor authentication, passkey/WebAuthn login,
  remote audit-log forwarding/SIEM integration, and cryptographically chained
  (tamper-evident) audit records. Audit logs are append-only by convention and
  can be altered by an administrator with database access.
- **Known dependency advisory.** `RUSTSEC-2026-0459` (`libsqlite3-sys` 0.37.0,
  CVE-2026-119375) affects the bundled SQLite WAL implementation; the patched
  `>=0.39.0` is blocked by `sqlx 0.9.0`'s dependency constraint and needs an
  upstream update. CI ignores exactly this advisory (any other advisory fails
  the build) and the exposure/limits are documented in
  [SECURITY.md](SECURITY.md#known-dependency-advisory-01).
- Frontend build requires Node.js >= 22 and npm (build-time only); the
  installed server needs neither.

