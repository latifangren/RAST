# RAST HTTP API

Base path: `/api`. All bodies are JSON (`Content-Type: application/json`) unless
noted. Timestamps are Unix epoch **milliseconds**.

## Authentication

1. `POST /api/auth/login` with `{"username","password"}` sets the session cookie
   (`rast_session`, HttpOnly) and returns the user plus a CSRF token.
2. Every subsequent request sends the cookie. Every **mutating** request
   (`POST`, `PUT`, `PATCH`, `DELETE`) must also send `X-CSRF-Token` with the
   token from the login response or `GET /api/auth/me`.
3. `POST /api/auth/logout` revokes the session.

Responses use this error shape and never leak internals:

```json
{"error": {"code": "forbidden", "message": "administrator role required"}}
```

| Status | Meaning |
| --- | --- |
| 400 | validation error |
| 401 | not authenticated / session expired |
| 403 | authenticated but not allowed (or CSRF mismatch) |
| 404 | object not found **or** not visible to this user |
| 409 | conflict (name exists, job cancelled) |
| 413 | upload too large |
| 429 | rate limited / name locked from this address (`Retry-After` header) |
| 503 | subsystem unavailable (e.g. Docker worker down) |

Paged responses: `{"items": [...], "page": 1, "perPage": 25, "total": 137}`.
All list endpoints accept `page` and `perPage` (bounded server-side).

## Public endpoints

| Method | Path | Description |
| --- | --- | --- |
| GET | `/healthz` | liveness for proxies (`ok`) |
| GET | `/api/bootstrap` | `{product, description, version, setupRequired, setupTokenRequired, registrationEnabled, maxUploadBytes, sessionTtlHours, serverTime}` |
| GET | `/api/setup/status` | `{setupRequired, tokenRequired, version}` |
| POST | `/api/setup` | `{token?, username, password, displayName?}` — creates the first admin, one-shot, disabled once an admin exists |
| POST | `/api/auth/login` | `{username, password}` → `{user, csrfToken, expiresAt}` |

`user` object (everywhere):

```json
{"id":1,"username":"admin","displayName":"Administrator","role":"admin|user",
 "active":true,"quotaBytes":10737418240,"usedBytes":0,"mustChangePassword":false,
 "createdAt":1700000000000,"updatedAt":1700000000000,"lastLoginAt":null}
```

## Session & profile

| Method | Path | Body / Notes |
| --- | --- | --- |
| GET | `/api/auth/me` | `{user, csrfToken, sessionExpiresAt, features:{docker,apps,backup,monitor,activityLogs,fileStation}, serverTime}` |
| POST | `/api/auth/logout` | clears cookie |
| POST | `/api/auth/password` | `{currentPassword, newPassword}`; revokes other sessions |
| GET | `/api/auth/sessions` | own sessions `{id, ip, userAgent, createdAt, lastSeenAt, expiresAt, current}` |
| DELETE | `/api/auth/sessions/{id}` | revoke one session |
| DELETE | `/api/auth/sessions` | revoke all other sessions |
| GET | `/api/auth/window-consents` | `{consents:[{caller, callerName, app, appName, createdAt}], callers, apps}`: which app (RAST AI is `agent`) may open which app's windows on the server as this account (host API 8) |
| POST | `/api/auth/window-consents` | `{caller, app, password, code}`: allow it; `app` is `files`, `mail`, `monitor` or `logs` (others 400); needs the current password, and a 6-digit or recovery `code` when 2FA is on (403 otherwise, as for the 2FA step-ups) |
| DELETE | `/api/auth/window-consents/{caller}/{app}` | withdraw it; the window sessions it allowed end at once |

A window session (an app's window on the server, host API 8) reaches its
own app's routes plus `GET /api/auth/me` (with `window: true` and
`windowApp`), `/api/events` (that app's events only), `/api/appearance`
and `/api/appfiles`; every other route answers `403 this window's session
reaches only its own app`. It lasts 12 hours from its start and is never
extended.

While `mustChangePassword` is set (administrator reset or temporary password),
every protected endpoint except `/api/auth/me`, `/api/auth/password`,
`/api/auth/logout` and `/api/events` answers `403 password change required
before using RAST`.

## Users (admin)

| Method | Path | Body |
| --- | --- | --- |
| GET | `/api/users?page&perPage&q` | list |
| POST | `/api/users` | `{username, password, role, displayName?, quotaBytes?, active?, mustChangePassword?, groupIds?, folderRules?, appRules?}` (see below) |
| PATCH | `/api/users/{id}` | `{displayName?, role?, active?, quotaBytes?, mustChangePassword?}` |
| DELETE | `/api/users/{id}` | deactivate (data preserved) |
| POST | `/api/users/{id}/password` | `{password, mustChangePassword?}` |
| GET | `/api/users/{id}/sessions` | active sessions |
| DELETE | `/api/users/{id}/sessions` | revoke all |

Rules enforced server-side: cannot demote/deactivate the last active admin,
cannot deactivate yourself.

`POST /api/users` can set up the whole account in one request. `active`
defaults to `true` and `mustChangePassword` to `false`. `groupIds`,
`folderRules` (`[{shareId? | shareName, rule}]`, rule `inherit|none|read|write`)
and `appRules` (`[{appId, rule}]`, rule `inherit|none|allow`) use the same
format as `PUT /api/users/{id}/groups` and `PUT /api/users/{id}/access-rules`.
Everything is validated before anything is written: an unknown group, shared
folder or application, or an invalid rule, answers `400` and creates no
account. The account, its groups and its direct rules are stored in one
transaction; `inherit` rules are not stored. The `user.create` audit entry
lists the groups and rules.

## File Station

Paths are **logical** paths: `/` is the user's home root. Shared folders are
mounted read-only or read-write under `/shared/<name>` (per ACL). Use
`/api/files/roots` to discover them.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/files?path=/&page=1&perPage=100&sort=name&order=asc&q=` | listing: `{path, breadcrumbs:[{name,path}], items:[entry], page, perPage, total, quota:{quotaBytes,usedBytes,freeBytes}}` |
| GET | `/api/files/roots` | `[{name:"Home", path:"/", kind:"home"}, {name:"team", path:"/shared/team", kind:"share", perms:"read|write|admin"}]` |
| GET | `/api/files/stat?path=` | single entry |
| POST | `/api/files/mkdir` | `{path}` (parent + name) |
| POST | `/api/files/upload?dir=/&name=file.bin&overwrite=false` | **raw stream** body; `Content-Length` required; returns entry |
| POST | `/api/files/upload/init` | chunked upload: `{"dir":"/","name":"file.bin","size":N,"overwrite":false}` → `{uploadId, chunkSize, offset, size, expiresAt}`; quota is reserved at init |
| POST | `/api/files/upload/chunk?uploadId=&offset=` | raw chunk body (max `chunkSize`, normally 64 MiB); offsets must be sequential; returns `{uploadId, received, size, offset}` |
| POST | `/api/files/upload/complete?uploadId=` | finalize chunked upload → file entry |
| DELETE | `/api/files/upload?uploadId=` | cancel chunked upload and release its quota reservation |
| GET | `/api/files/download?path=` | streamed, `Content-Disposition: attachment`, supports `Range` |
| GET | `/api/files/preview?path=` | inline preview for images/PDF/text; sandboxed CSP |
| GET | `/api/files/text?path=&maxBytes=262144` | `{content, truncated, encoding}` |
| POST | `/api/files/rename` | `{path, newName}` |
| POST | `/api/files/copy` | `{paths:[], destDir}` → `{jobId}` |
| POST | `/api/files/move` | `{paths:[], destDir}` → `{jobId}` |
| POST | `/api/files/delete` | `{paths:[]}` → moves to recycle bin, `{jobId}` |
| GET | `/api/files/search?q=&path=&type=&page=` | recursive search (bounded) |
| GET | `/api/files/usage` | `{quotaBytes, usedBytes, trashBytes, byType:{...}}` |
| GET | `/api/files/trash?page=` | `{items:[{id, originalPath, sizeBytes, kind, deletedAt}], total}` |
| POST | `/api/files/trash/restore` | `{ids:[]}` |
| POST | `/api/files/trash/delete` | `{ids:[]}` permanent delete (irreversible) |
| DELETE | `/api/files/trash` | empty the bin |

Entry object:

```json
{"name":"report.pdf","path":"/docs/report.pdf","kind":"file|dir",
 "size":1234,"modifiedAt":1700000000000,"mime":"application/pdf",
 "readable":true,"writable":true,"trashed":false}
```

Shared folders (admin CRUD; ACL enforced on every files endpoint):

| Method | Path | Body |
| --- | --- | --- |
| GET | `/api/shares` | `[{id,name,path,description,members:[{userId,username,perms}],createdAt}]` |
| POST | `/api/shares` | `{name, description?, members:[{userId, perms:"read|write|admin"}]}` |
| PATCH | `/api/shares/{id}` | `{name?, description?, members?}` |
| DELETE | `/api/shares/{id}` | removes the share definition, keeps data |

## Docker (admin; app id `applications`)

Requires `RAST_DOCKER_ENABLED=true` and a running `rast-worker.service`.
When unavailable: `503` with `{"error":{"code":"unavailable","message":"docker worker unavailable"}}`
and `/api/docker/status` reports why.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/docker/status` | `{enabled, available, version, reason, workerVersion, workerOutdated}`; `workerOutdated` is true when the Docker helper runs another RAST version (it needs `systemctl restart rast-worker.service`; helpers before 0.9.1 report no version) |
| GET | `/api/apps` | managed apps with status (read-only grant: no `env`/`compose`; `envCount`, `secretCount`, first line of `lastError`) |
| POST | `/api/apps` | `{name, compose, env:[{key,value,secret}]}` → validates compose then `{app, jobId}` |
| GET | `/api/apps/{id}` | detail: status, containers, ports, volumes, resources, lastError |
| POST | `/api/apps/{id}/start` | |
| POST | `/api/apps/{id}/stop` | |
| POST | `/api/apps/{id}/restart` | |
| POST | `/api/apps/{id}/redeploy` | `{compose?, env?}` |
| GET | `/api/apps/{id}/logs?tail=200` | `{lines:[{ts,stream,message}]}` (admin only) |
| GET | `/api/apps/{id}/history` | deployment history (read-only grant: no `detail`) |
| DELETE | `/api/apps/{id}?removeVolumes=false` | confirmation required; volumes kept by default |
| GET | `/api/docker/containers` | every container on the host (`docker ps -a`), flagged `managed:true|false` with the app `slug` |
| POST | `/api/docker/import` | `{containerIds:[]}` explicit import |

Env values marked `secret:true` are encrypted at rest and returned masked
(`"••••"`); submit a new value to change them.

### Docker engine (admin only)

Raw containers, images and volumes, as in Docker Desktop. Container ids are the
full id or a unique prefix of at least 12 hex characters. Changes are audited
(`docker.container.*`, `docker.image.*`, `docker.volume.remove`) and announced
with the admin event `docker.inventory`. A refusal by Docker (image in use,
container gone…) is `409 conflict` with Docker's message.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/docker/containers/{id}` | `{container, inspect, managed, slug, appId, terminal:{allowed, reason}}`; `inspect` has image, command, ports, mounts, env, labels, restart policy, privileged, networks, times, exit code, health |
| POST | `/api/docker/containers/{id}/start` | `docker start` |
| POST | `/api/docker/containers/{id}/stop` | `docker stop` |
| POST | `/api/docker/containers/{id}/restart` | `docker restart` |
| DELETE | `/api/docker/containers/{id}?confirm=<name>` | `docker rm --force`, never `-v`: volumes stay. `confirm` must equal the container name. Containers of a managed app → `409` (delete the app) |
| GET (WebSocket) | `/api/docker/containers/{id}/terminal` | Interactive shell in a running container; see below |
| GET | `/api/docker/containers/{id}/logs?tail=300&since=<unix secs>` | `{lines:[{ts, stream:"stdout"|"stderr", message}], tail}`, both streams merged by time; `tail` ≤ 2000 |
| GET | `/api/docker/stats` | `{items:[{id, name, cpuPercent, memoryBytes, memoryLimitBytes, memoryPercent, netRxBytes, netTxBytes, blockReadBytes, blockWriteBytes, pids}], sampledAt}` |
| GET | `/api/docker/images` | `{items:[{id, repository, tag, reference, digest, sizeBytes, size, createdAt, createdSince, containers, usedBy:[names], inUse}], totalBytes}`; untagged images have an empty `reference` |
| GET | `/api/docker/images/inspect?image=<ref>` | `{id, tags, exposedPorts:[{port, protocol}], volumes:[paths], env:[{key, value}], cmd, entrypoint, workingDir, user, os, architecture, sizeBytes, created}`; `404` when the image is not on the server. Used to prefill "Run image", which creates a normal app through `POST /api/apps` |
| POST | `/api/docker/images/pull` | `{image}` → `{jobId, image}`; job kind `docker.pull`, audited when it ends |
| POST | `/api/docker/images/remove` | `{image}` (reference or id); never forced, so images in use stay |
| POST | `/api/docker/images/prune` | removes untagged images no container uses → `{deleted, reclaimed}` |
| GET | `/api/docker/volumes` | `{items:[{name, driver, scope, mountpoint, labels, project, anonymous, inUse, usedBy:[names], app}]}`; `app` is the managed app slug that owns it |
| POST | `/api/docker/volumes/remove` | `{name, confirm}`; `confirm` must equal `name`. Volumes in use or owned by a managed app → `409` |

Image references accept letters, digits and `. _ - / : @`, must start with a
letter or digit and have no empty path segment. Volume names follow Docker's
`[A-Za-z0-9][A-Za-z0-9_.-]*`.

`terminal.allowed` is false for privileged containers, containers sharing the
host's processes, memory (IPC) or network, with devices or extra capabilities
such as `SYS_ADMIN`, and containers that bind-mount `/`, a system folder
(`/etc`, `/root`, `/home`, `/usr`, `/var/lib`, `/proc`, …), a parent of one
(such as `/var`) or the Docker socket.

#### Container terminal

`GET /api/docker/containers/{id}/terminal` upgrades to a WebSocket. The
request must come from the RAST page: its `Origin` must match the host it was
sent to or `public_url` (otherwise `403` before the upgrade). Then:

1. Within 10 seconds the browser sends a text message
   `{"type":"start","csrf":"<csrfToken from /api/auth/me>","cols":N,"rows":N}`.
2. The server answers `{"type":"ready","container":"<name>"}` once the shell
   runs, or `{"type":"error","message":"…"}` and closes (bad token, container
   stopped or refused by the terminal policy, 4 terminals already open, …).
3. Keyboard input goes as binary messages, terminal output comes back as
   binary messages; `{"type":"resize","cols":N,"rows":N}` changes the size
   (cols 10–500, rows 2–200).
4. When the shell ends the server sends `{"type":"exit","code":N}` (`null`
   when unknown) and closes. Closing the WebSocket hangs up the shell.

The session is re-checked every minute; signing out, a revoked session or a
lost admin role sends an `error` message and closes the terminal. A terminal
without keyboard input for 60 minutes is closed. Every opening is audited as
`docker.container.exec` (success or failure, never the typed commands).

## Terminal

Root shells on the server for administrators; shells in their own sandbox
container for accounts granted the `terminal` app ([TERMINAL.md](TERMINAL.md)).
The app policy refuses everyone else (`403`).

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/terminal` | administrators: `{available:true, mode:"root", shellUser, open, max, sessions:[{id, number, createdAt, attached, program}]}` or `{available:false, reason:"off"\|"error", message?, enableCommand}`; others: `{available:true, mode:"sandbox", shellUser, image:"ready"\|"building"\|"missing"\|"failed", imageError, limits:{memoryMb, cpus, network}, max, sessions}` or `{available:false, mode:"sandbox", reason:"docker"\|"error", message}` |
| POST | `/api/terminal/setup` | sandboxes: start building the image if it is missing (returns at once: `{image, imageError}`; poll `GET /api/terminal`) |
| DELETE | `/api/terminal/sessions/{id}` | end one of the caller's shells (audited `terminal.close`) |
| GET (WebSocket) | `/api/terminal/ws` | open a shell or show an open one again; see below |

The WebSocket follows the container terminal's rules (same origin, CSRF token
in the first message, session re-checked every minute) with these
differences: the start message may carry `"session":"<id>"` to reattach to an
open shell (its recent output is sent first); `ready` is
`{"type":"ready","session":{…},"created":bool}`; a shell opened in another
window sends `{"type":"detached"}` to this one; and closing the WebSocket only
detaches — the shell keeps running. A new shell is audited as `terminal.open`
(detail `root` or `sandbox`). A new sandbox shell is refused while the image
is not built yet or the home folder is over its quota.

## RAST AI (app id `agent`)

RAST AI is an App Center app package; its source, API reference and
releases live in the package repository:
<https://github.com/Enricko/rast-packages/tree/main/apps/ai-agent>. RAST
hands `/api/ai/*` to the package's server while it runs.

## Mail (app id `mail`)

Every account gets `username@<domain>` once an administrator sets the mail
domain; shared addresses go to accounts and groups. Setup:
[MAIL.md](MAIL.md).

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/mail` | `{domain, addresses:[{id, address, kind, name, counts:{inbox?, spam?, drafts?}}], sending, receiving, maxMessage}` (makes the account's own address when missing) |
| GET | `/api/mail/threads?box=all\|<addressId>&folder=inbox\|starred\|sent\|drafts\|all\|spam\|trash&q=&page=` | 50 conversations a page: `{threads:[{threadId, addressId, latestId, subject, snippet, participants, count, unread, starred, hasAttachments, drafts, failed, folders, date}], total, page, pageSize}`. `q` understands `from:`, `to:`, `subject:`, `has:attachment`, `is:unread\|read\|starred`, `before:`/`after:YYYY-MM-DD` and words |
| GET | `/api/mail/threads/{threadId}?folder=` | the conversation's messages (marks them read) |
| GET | `/api/mail/messages/{id}` | `{id, threadId, addressId, folder}` |
| GET | `/api/mail/messages/{id}/html[?images=1]` | the HTML body as a page with no scripts (`sandbox`, `script-src 'none'`); pictures from the web only with `images=1`; header `x-rast-remote-images: 1` when it has some |
| GET | `/api/mail/messages/{id}/attachments/{index}` · `/raw` | an attachment · the whole message (`.eml`), as downloads |
| POST | `/api/mail/messages/action` | `{threadIds?, ids?, folder, action}`; `action` = `read`, `unread`, `star`, `unstar`, `archive`, `inbox`/`restore`/`notspam`, `trash`, `spam`, `delete` (from Trash and Spam only) |
| POST | `/api/mail/trash/empty` | `{box, folder:"trash"\|"spam"}` |
| POST | `/api/mail/send` | `{from:addressId, to[], cc[], bcc[], subject, text, html?, attachments:[upload], replyTo?, forwardOf?, draftId?}` → `{id, threadId}`; 50 recipients, 25 MB. The server's own addresses get it at once; others through SMTP (`status` `sending` → `sent`/`failed`) |
| POST | `/api/mail/messages/{id}/retry` | send a failed message again |
| POST · DELETE | `/api/mail/drafts` · `/api/mail/drafts/{id}` | keep the compose window (`draftId` updates) · throw a draft away |
| POST · DELETE | `/api/mail/uploads?name=` · `/api/mail/uploads/{token}` | a file for the compose window (raw body, `Content-Type`) → `{token, name, type, size}` |
| GET | `/api/mail/admin` | admin: domain, `sending` (`mode`: `off`\|`relay`\|`direct`, `queue`), `dkim`, `server` (settings, listener status, last mail, helper), `fetch` (IMAP mailboxes, no passwords), `hook`, SMTP (no password), receiving (Worker address, code, last mail), every address with holders and message counts |
| PUT | `/api/mail/admin/domain` · `/api/mail/admin/smtp` | admin: `{domain}` · `{host, port, security:"tls"\|"starttls"\|"none", username, password}` (saving chooses the SMTP service for sending; empty host turns it off; empty password keeps it) |
| PUT | `/api/mail/admin/sending` | admin: `{mode:"off"\|"relay"\|"direct"}`; `direct` makes a DKIM key when there is none |
| POST | `/api/mail/admin/sending/test` (also `/smtp/test`) | admin: `{to?}`: signs in to the SMTP service or checks outgoing port 25, then sends a test to `to` → `{ok, detail}` |
| POST | `/api/mail/admin/queue/{id}/now` · `/cancel` | admin: try a waiting message now, or stop trying |
| POST | `/api/mail/admin/dkim` | admin: a new DKIM key for the domain |
| GET | `/api/mail/admin/dns` | admin: `{domain, hostname, resolver, records:[{kind, name, value, purpose, found, state:"ok"\|"missing"\|"different"\|"info", note}]}` |
| PUT | `/api/mail/admin/server` | admin: RAST's SMTP server `{hostname, receive, port, bind, certPath, keyPath}`; restarts the listener |
| POST | `/api/mail/admin/server/port` | admin: allow ports below 1024 through the terminal helper (RAST restarts) |
| POST · PUT · DELETE | `/api/mail/admin/fetch[/{id}]` | admin: IMAP mailboxes `{host, port, security, username, password, folder, addressId, keepCopy, enabled, existing}` |
| POST | `/api/mail/admin/fetch/test` · `/fetch/{id}/check` | admin: sign in without saving (`{…, id?}` → `{ok, detail}`) · fetch now (→ the mailbox) |
| POST | `/api/mail/admin/hook/key` | admin: a new webhook key → `{key, url}`, shown once |
| POST | `/api/mail/admin/inbound/secret` | admin: a new secret for the Worker, shown once |
| POST · PUT · DELETE | `/api/mail/admin/addresses[/{id}]` | admin: `{localPart, displayName, members:[{kind:"user"\|"group", id}]}`; PUT also takes `enabled`; DELETE removes a shared address (or one whose account is gone) with its mail |
| POST | `/api/mail/inbound/hook/{key}` | **public**, for mail services: a raw message (`message/rfc822`), multipart or urlencoded form (Mailgun `body-mime`, SendGrid `email` + `envelope`) or JSON (Postmark `RawEmail`); `?to=` names the recipient when the body does not; `401` for a wrong key, `200 {delivered}` otherwise |
| POST | `/api/mail/inbound` | **public**, for the Cloudflare Email Worker: raw message body with `x-rast-mail-from`, `x-rast-mail-to`, `x-rast-mail-time`, `x-rast-mail-signature` (HMAC-SHA256 of `time\nfrom\nto\n` + body); 404 for an unknown address |

## Resource monitor

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/monitor/snapshot` | latest sample: `{ts, host:{cpuPercent, cpuCores, loadAvg:[...], memoryUsed/Total, swapUsed/Total, uptimeSecs}, disks:[{mount, totalBytes, usedBytes}], network:{rxBytesPerSec, txBytesPerSec, rxTotal, txTotal}, containers:[{name, cpuPercent, memoryBytes}], components:[...]}`, `unavailable` + `reason` when sampling failed |
| GET | `/api/monitor/history?metric=cpu&points=120` | ring buffer, bounded retention |
| GET | `/api/monitor/containers` | container resources (empty when Docker unavailable) |

Container inventory (names/ids/resources) is returned only to administrators
and accounts allowed to use Applications; other accounts receive
`containers: []` with `containersRestricted: true` — in REST responses and in
live `monitor` events, re-evaluated per sample. Disks exclude overlay,
container-runtime and virtual filesystems for everyone.

Live updates: `GET /api/events` (SSE). Events: `monitor` (every interval),
`job.queued|start|progress|done|failed|cancelled`, `notice`.
Each event has `event: <kind>`, `data: {...}`; include `id` for `Last-Event-ID`.

## Backup Center (admin; read-only grant sees status metadata)

Archives contain the account database (password/session hashes), the server
master key, configuration and optionally every user's files, so downloading,
the restore guide and every mutation are administrator-only regardless of
group grants. A read-only `backup` grant receives status metadata only:
`fileName`, `sha256` and `note` are empty, `error` is generic and
`downloadable` is `false`.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/backups?page=` | `{items:[{id,fileName,sizeBytes,sha256,scope:[],status,note,createdAt,finishedAt,error,downloadable}], total}` |
| POST | `/api/backups` | `{scope:["db","config","users","apps"], note?}` → `{jobId}` |
| DELETE | `/api/backups/{id}` | delete archive |
| GET | `/api/backups/{id}/download` | streamed archive (admin only, audited as `backup.download`) |
| GET | `/api/backups/schedule` | `{enabled, frequency, timeOfDay, weekday, retentionCount, scopes, lastRunAt, nextRunAt}` |
| PUT | `/api/backups/schedule` | update schedule |
| POST | `/api/backups/{id}/verify` | integrity check |
| GET | `/api/backups/restore-guide?backupId=` | `{steps:[...], warning, rollback}` (admin only); user files are restored into the storage roots, never `/` |

## App Center (admins and granted groups)

Verified runtimes installed side by side under `<data_dir>/packages/`.
App Center is for administrators and the members of groups granted the
`packages` application (`allow`); everyone else gets 403. Both may check,
install, update, change the default, remove, uninstall, cancel package jobs and
edit consumers (`canManage:true`); approving a new GitHub source stays
administrator-only. Every mutation is audited (`package.install`,
`package.update`, `package.reinstall`, `package.activate`, `package.remove`,
`package.uninstall`, `package.consumer_*`, `package.source_approve`,
`package.catalog_check`, `job.cancel`). Installs and updates run as jobs
(`job.*` events with kind `package.install|update|reinstall`, delivered to
every account that may open App Center); `POST /api/jobs/{id}/cancel`
stops one until its files are moved into place (progress message `Moving into
place`), after which it finishes.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/packages` | `{catalog:{url,name,official,keyId,officialKey,sequence,generatedAt,expiresAt,checkedAt,lastAttemptAt,nextCheckAt,intervalMinutes,checking,stale,expired,lastError}, host:{os,arch,target,libc,glibcVersion,kernel,rastVersion}, shell:{enabled,installed,active,profile,binDir,syncCommand,system:{enabled,linked,pending,displaced,directory,watcher}}, counts:{all,installed,updates,updatesReady}, canManage, apps:[{id,name,description,installed,removable}], packages:[PackageView]}`. `PackageView.system` is the runtime the operating system already has (`{command,path,realPath,version,versionCommand,output,source:"apt"\|"snap"\|"manual",sourcePackage,onPath,displaced,detectedAt}`, `displaced` while a manual install is moved aside for the system-wide link; the version is read by running the command, confined), `terminal` what a login shell runs (`{command,source:"package-center"\|"system",version,path}`); an update with `fromSystem: true` installs a newer version of the system runtime's release line next to it. `installed` counts system runtimes |
| GET | `/api/packages/{id}` | `{package: PackageView, jobs:[{jobId,packageId,version,action,status,progress,total,message,error,username,createdAt,finishedAt}]}`; `message` of a finished job is a summary (`Installed and verified Go 1.26.11 · RAST default`) |
| POST | `/api/packages/check` | fetch and verify the signed catalog now (also looks for new releases of imported packages) → `{catalog}`; a refused catalog keeps the last verified one and reports `lastError`/`stale` |
| POST | `/api/packages/{id}/install` | `{version, makeDefault?}` → `{jobId}`; only versions of the verified catalog that are compatible with this host; 503 while the catalog is expired |
| POST | `/api/packages/{id}/update` | `{version?, makeDefault?}` → `{jobId}`; without `version`: newest compatible version of the default's channel (without a default: of the system runtime's release line). Installs next to the current version, which stays for rollback. Without `makeDefault`, the first App Center version becomes the default unless the system already provides the command |
| PUT | `/api/packages/{id}/default` | `{version}` → `{ok, activation:{shims,conflicts}}`; switches `runtimes/<id>/current` and the `bin/` shims atomically. `{system: true}` goes back to the system's runtime: removes `current` and the shims, keeps the installed versions (400 without a system runtime on PATH, 409 while consumers follow the default) |
| DELETE | `/api/packages/{id}/versions/{version}?confirm={version}` | `confirm` must repeat the version; the default and pinned versions are refused (409) |
| DELETE | `/api/packages/{id}?confirm={id}` | uninstall: removes every installed version, `current` and the `bin/` shims (the system's own runtime, if any, is used again). `confirm` must repeat the id; 409 while any consumer uses the package, 404 when nothing is installed |
| POST | `/api/packages/apps/{id}/install` | install one of RAST's optional apps again (`applications` = Docker, `backup` = Backup Center) → `{ok, changed, apps}`; 400 for built-in apps, 404 for unknown ids |
| POST | `/api/packages/components/{id}/install` | administrators: add what a server component is missing (`libreoffice`: Writer, Calc and Impress for RAST AI's documents as pages) with apt from the server's Ubuntu sources (also `fail2ban`, `ufw`, and the CPU's `intel-microcode` or `amd64-microcode`, offered on Control Panel → Security; they also send `security.changed`) → `{jobId}` (job kind `package.component`, `package.changed` with `packageId: "component:<id>"`). The root terminal helper starts apt in a unit of its own (`rast-component-<id>`, `--no-install-recommends`, in the build already there: `-nogui` or not); the job shows apt's last line and checks the parts are there when it ends. 403 for others (App Center groups included), 404 for unknown ids, 409 when it is complete or another install runs. `GET /api/packages` lists them as `components`: `{id, name, summary, about, usedBy, parts:[{id,label,installed}], installed: all\|some\|none, version, packages, canInstall, jobId}` |
| DELETE | `/api/packages/apps/{id}?confirm={id}` | uninstall an optional app → `{ok, changed, apps}`: it disappears from every desktop and its API answers 403 for every account, administrators included. Data, containers and backup schedules stay. `confirm` must repeat the id. Both calls publish `access.changed` (`reason: app_installed\|app_uninstalled`, `appId`) and `package.changed` (`reason: app`) and are audited (`package.app_install`, `package.app_uninstall`) |
| POST | `/api/packages/consumers` | `{name, packageId, version\|null, description?}`; `null` follows the default, a version pins it (and protects it from removal) |
| PUT / DELETE | `/api/packages/consumers/{id}` | edit / delete a consumer |
| POST | `/api/packages/github/inspect` | `{url}` (repository or release link) → `{inspectionId, repo, repoUrl, release, manifest, manifestSha256, checks:[{label,status,detail}], official, sourceApproved, sourceApprovedBy, hostTarget, compatible, reason, artifact, alreadyInstalled, expiresAt}`; nothing is installed |
| POST | `/api/packages/github/install` | `{inspectionId, approveSource, makeDefault?}` → `{jobId}`; `approveSource: true` is administrator-only (403); pinned to the inspected release and digests (inspection valid 30 minutes). Ownership is checked again: 409 when the id belongs to another source, repository or publisher, to the official catalog, or the package provides an official command name; 503 when no verified catalog is loaded or the kernel lacks Landlock. The source approval is recorded only once the install is queued |

`PackageView`: `{id, name, description, homepage, license, publisher:{id,name,url}, packageType, official, source, sourceRepo, inCatalog, verification:{label,detail}, installed:[{version,revision,channel,isDefault,status,path,executables:[{name,path}],bundled,target,artifact,sizeBytes,installedAt,installedBy,checkOutput,pinnedBy,releaseTag}], defaultVersion, defaultExecutables, latest, versions:[{version,revision,channel,channelLabel,channelStatus,compatible,reason,prerelease,targets,artifact,bundled,extensions,executables,installedRevision,releaseDate,notes}], unsupported:[{version,reason}], updates:[{from,to,channel,replacesDefault,revision}], detected:[{version,channel,state,detail,detectedAt,source,releaseUrl}], updateState: none|detected|ready, unavailableReason, consumers:[{id,name,packageId,version,followsDefault,effectiveVersion,executables,description,createdBy,updatedAt}], activeJob}`.
`updates` are verified versions ready to install; `detected` are new upstream
versions the catalog announces while its workflow verifies them (not
installable). Manifest format: [`rast-package.schema.json`](rast-package.schema.json).

## Activity logs

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/logs?page&perPage&actor&action&result&from&to&q` | admin sees all, users see their own |
| GET | `/api/logs/actions` | filter options |
| GET | `/api/logs/export` | CSV download |

## Jobs

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/jobs?page&perPage&status` | own jobs (admin: all) |
| GET | `/api/jobs/{id}` | `{id, kind, status, progress, total, message, result, error}` |
| POST | `/api/jobs/{id}/cancel` | cooperative cancellation → `{ok, cancelRequested}` (`false` when the job already finished); the owner, an administrator, or for package jobs any App Center manager |

## System & settings (admin)

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/system/info` | host, server, counts, database, storage (admin) |
| GET | `/api/system/components` | component health list (admin) |
| GET | `/api/settings` | control panel settings |
| PATCH | `/api/settings` | `{siteName?, loginMessage?, auditRetentionDays?, trashRetentionDays?, defaultQuotaBytes?}` |
| GET | `/api/settings/storage` | storage dirs, usage, shares |

## Security (admin; Control Panel → Security)

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/security/firewall?fresh=1` | through the root helper (one fixed read-only script): `{checkedAt, helper, helperError?, backend:"ufw"\|"firewalld"\|"iptables"\|"nftables"\|null, active, ufw:{active, incoming, outgoing, routed, logging, rules:[{to, action, from, comment, v6}]}, firewalld, iptables/ip6tables:{policies, rules, chains, raw, filter:[chain], nat:[chain] (IPv4 only), natRaw}, nftables, fail2ban:{installed, running, enabled:bool\|null, jails:[{name, currentlyFailed, totalFailed, currentlyBanned, totalBanned, banned, bannedMore, bantime, findtime, maxretry, ignoreip}], settings:{ssh, maxRetry, findMinutes, banMinutes, ignore}, managed}, blocked:{total, hours:[{ts, count}×24], sources, ports, recent}, ssh:{total, sources}, ports:[{proto, port, addresses, process, exposure:"open"\|"limited"\|"blocked"\|null, exposureDetail}], localPorts, truncated, installing:{fail2ban, ufw}}`; a chain is `{name, policy, builtin, owner:"ufw"\|"docker"\|"fail2ban"\|"tailscale"\|"kubernetes"\|"libvirt"\|null, references, rules:[{spec, target, jump, protocol, source, destination, inInterface, outInterface, ports, sourcePorts, states, comment, extra}]}` read from `iptables -S`; `installing` holds the job ids of fail2ban / ufw installs running now; `settings` are RAST's own fail2ban settings (`managed`: RAST wrote `/etc/fail2ban/jail.d/rast.local`), else what the running sshd jail uses; answers within 10 s share one look unless `fresh=1` |
| POST | `/api/security/fail2ban/unban` | `{jail, ip}` → the new report (audited as `security.fail2ban.unban`) |
| POST | `/api/security/fail2ban/ban` | `{jail, ip}`: bans an address in a running jail (never 127.0.0.1, ::1 or your own address) → the new report (audited as `security.fail2ban.ban`) |
| POST | `/api/security/fail2ban/service` | `{enabled}`: `systemctl enable --now` / `disable --now fail2ban` through the root helper → the new report (audited as `security.fail2ban.service`) |
| PUT | `/api/security/fail2ban/settings` | `{ssh, maxRetry:1–100, findMinutes:1–10080, banMinutes:0–525600 (0 = for good), ignore:[address or network, ≤50]}` → written to `/etc/fail2ban/jail.d/rast.local` (the file before is kept as `rast.local.rast-before` and put back when `fail2ban-client -t` refuses the new one), then `fail2ban-client reload` → the new report (audited as `security.fail2ban.settings`) |
| GET | `/api/security/certificates` | `{warnDays, criticalDays, checkedAt, nextCheckAt, checking, items:[{key, host, port, sources, custom, hidden, status:"ok"\|"warning"\|"critical"\|"expired"\|"untrusted"\|"error"\|"pending", daysLeft, result:{checkedAt, address, error, trusted, trustError, subject, issuer, notBefore, notAfter, names, namesMore, serial, fingerprint, protocol}}], hidden:[…]}`; domains come from `public_url`, `/etc/cloudflared/config.yml`, nginx, Apache and Caddy, plus the ones added here |
| POST | `/api/security/certificates` | `{host, port?}` (a domain, `domain:port`, an `https://` address or an IP) → added and checked, answers the view |
| POST | `/api/security/certificates/check` | `{}` checks every domain in the background (`checking: true`, then `security.changed`); `{host, port}` checks one and answers when done |
| POST | `/api/security/certificates/remove` · `/restore` | `{host, port}`: an added domain is removed, a detected one hidden · shown again |
| PUT | `/api/security/certificates/settings` | `{warnDays}` (1–90, default 14) |
| POST | `/api/security/firewall/enable` | `{enabled}`: `ufw --force enable` / `ufw disable` through the root helper → the new report (audited as `security.firewall.enable`) |
| POST | `/api/security/firewall/rules` | `{action:"allow"\|"deny"\|"reject"\|"limit", port?, proto?:"any"\|"tcp"\|"udp", from?, interface?, comment?}` → an inbound ufw rule (`ufw <action> in [on IFACE] from FROM to any [port P] [proto X] [comment C]`); ports `22`, `80,443`, `8000:8100` (a list or range needs tcp or udp), `from` an address or network; comment ≤ 80 characters without quotes → the new report |
| POST | `/api/security/firewall/rules/delete` | `{spec}` as in `ufw.added[].spec` (a line of `ufw show added` without `ufw `); deleted only when that exact rule still exists (else 400 "That rule changed meanwhile") → the new report; rules are audited as `security.firewall.rule.add` / `.delete` |
| GET | `/api/security/policy` | `{policy:{idleLogoutMinutes, clearSessionsOnStart, lockoutEnabled, lockoutAttempts, lockoutMinutes, autoBlock, blockAttempts, blockWindowMinutes, blockDays, firewallNotify}, requireTwoFactor, sessionTtlHours, secureCookies, publicUrl, trustedProxies, trustForwardedHeaders, cpu:[{name, status, tone}], kernelMitigations, microcode:{component:"intel-microcode"\|"amd64-microcode", installed, jobId}\|null}` |
| PUT | `/api/security/policy` | any of the policy fields, plus `requireTwoFactor:"off"\|"admins"\|"all"` (requiring it needs 2FA on your own account first) → the view; limits: idle 0–1440 min (0 = never), lockout 3–50 attempts / 1–1440 min, auto block 3–100 attempts within 1–1440 min for 0–365 days (0 = for good) |
| GET | `/api/security/autoblock` | `{blocked:[{value, addedAt, expiresAt, source:"auto"\|"manual", note, addedBy}], allow:[…]}` |
| POST | `/api/security/autoblock` | `{list:"block"\|"allow", value, note?, days?}` (an address or a network up to /8 or /16 for IPv6; your own address and this machine are refused for the block list) → the lists |
| POST | `/api/security/autoblock/remove` | `{list, value}` → the lists |

RAST looks at the firewall every 5 minutes and tells administrators when it or
fail2ban stops (and when it is back); it checks certificates every 6 hours and
tells them once per step when one enters the warning window, 3 days, expires,
is not trusted, or fails two checks in a row. Everything is kept in `settings`
(`security.*` keys).

Auto Block counts failed sign-ins (unknown account, wrong password, wrong
2-factor code) per address; once an address reaches the limit within the
window, every request from it gets `403 {"error":{"code":"blocked"}}` until the
block runs out. Addresses come from `trusted_proxies` / `X-Forwarded-For` like
the audit log, this machine is never blocked, and the allow list wins over the
block list. `GET /api/auth/me` carries `idleLogoutMinutes` (0 for app windows
on the server): the desktop signs out after that long without input.

## Network (admin; Control Panel → Network)

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/network` | read-only: `{checkedAt, hostname, searchDomains, gateways:[{family:"ipv4"\|"ipv6", address, interface, metric, protocol}], dns:[{address, interface, source}], dnsSource, proxy:[{name, value, from}], manager:"netplan"\|"NetworkManager"\|"systemd-networkd"\|null, configFiles, interfaces:[{name, kind:"ethernet"\|"wifi"\|"vpn"\|"bridge"\|"bond"\|"vlan"\|"docker"\|"container"\|"virtual"\|"loopback", state:"connected"\|"disconnected"\|"off", operstate, mac, mtu, speedMbps, addresses:[{family, address, prefix, dynamic, scope}], dhcp, master, altNames, driver, vendor, model, networkFile, wifi:{ssid, signalDbm, frequencyMhz, rxBitrate, txBitrate}, rxBytes, txBytes}], routes, routes6:[{destination, gateway, interface, protocol, scope, metric, source, linkDown, kind}], problems}`; answers within 2 s share one look |

RAST reads `/sys/class/net`, resolv.conf, `/etc/environment` and
`networkctl` itself; addresses, routes and Wi-Fi come from `ip -j` and `iw`,
through the root helper (one fixed read-only script) where `rast.service`
keeps netlink closed. The netplan files are listed by name only. Proxy
passwords show as `•••`.

## Chunked uploads (large files behind proxies)

Cloudflare and some reverse proxies cap a single request body (100 MB on the
Cloudflare free plan). Clients split larger files into `chunkSize` pieces:

1. `POST /api/files/upload/init` reserves quota and returns `chunkSize`/`expiresAt`.
2. Send chunks sequentially with `POST /api/files/upload/chunk?uploadId=..&offset=..`
   (raw body, `Content-Length` required; offset must equal bytes received so far).
3. `POST /api/files/upload/complete?uploadId=..` atomically moves the temp file
   into place, commits the quota usage and returns the file entry.
4. `DELETE /api/files/upload?uploadId=..` cancels and releases the reservation.

Sessions expire after 24 hours (stale temp files and reservations are cleaned
up automatically); only the initiating user may write to or complete an upload.


## Appearance (per user)

Every account has its own wallpaper and theme, stored server-side in SQLite.
Uploaded wallpapers are private: only the owner can read or delete them.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/appearance` | `{theme, accent, wallpaper:{kind,builtinId,uploadId,color,fit,position,overlay}, widgets:[{id,x,y}], widgetsCustomized, taskbarPins:[appId], desktopIcons:[{id,col,row}]\|null, uploads:[{id,width,height,sizeBytes,mime,createdAt,url}], limits:{maxBytes,maxUploads}}` |
| PUT | `/api/appearance` | `{theme?, accent?, wallpaper:{kind?,builtinId?,uploadId?,color?,fit?,position?,overlay?}, widgets?:[{id,x,y}], taskbarPins?:[appId], desktopIcons?:[{id,col,row}]\|null}` (partial merge: omitted fields keep their saved value; `widgets`, `taskbarPins` and `desktopIcons`, when present, replace the whole list; concurrent updates are serialised). `desktopIcons` is the account's desktop layout: grid cells from the top left (0–63), at most 64 icons, one per cell and app id; `null` means the default layout (every app the account may open, in order); `[]` is an empty desktop |
| GET | `/api/appearance/wallpapers` | owner-only list of uploaded wallpapers |
| POST | `/api/appearance/wallpapers` | raw image body (`image/jpeg`, `image/png` or `image/webp`, max 10 MiB, Content-Length required) -> created upload; validated by magic bytes and dimensions |
| GET | `/api/appearance/wallpapers/{id}` | streamed image, owner only (`404` for every other account, including admins, also when revalidating); `Cache-Control: private, no-cache` + ETag, so a shared browser never reuses a previous account's image without the owner check |
| DELETE | `/api/appearance/wallpapers/{id}` | deletes the file; if it is the active wallpaper the account falls back to the default built-in |
| POST | `/api/appearance/reset` | reset wallpaper to defaults (theme, accent, widgets, taskbar pins and desktop icons are kept) |

Allowed values: theme `light|dark|system`, accent `ocean|forest|teal|sage|amber|terracotta|rose|plum|indigo|graphite`, kind `builtin|upload|color`,
fit `cover|contain|center`, position `center|top|bottom|left|right|top-left|top-right|bottom-left|bottom-right`,
overlay `0..60` (percent), built-in ids `alpine-dawn|forest-mist|coastal-calm|desert-dusk`,
colors `#RRGGBB`. Limits: 10 MiB per image, 20 images and 100 MiB total per user.
Widgets: ids `health|cpu-memory|storage|network`, each at most once, at most 4;
`x`/`y` are the card's preferred position as fractions (`0..1`) of the free
desktop area, so the layout scales with the browser and cards stay on screen
(rounded to 4 decimals; unknown ids or out-of-range values are `400`).
`widgetsCustomized` is `false` until the account saves a widget list (any
`widgets` value, including `[]`); until then the desktop shows System Health and
CPU & Memory when the account may use Resource Monitor.
Taskbar pins: application ids (`files|applications|monitor|backup|logs|controlpanel`)
in taskbar order, each at most once; `[]` means nothing pinned. Every account
starts with `["files","monitor","controlpanel"]`. Pins for applications the
account cannot open are kept but not shown.
Theme, accent, wallpaper, widgets and taskbar pins survive restarts, logout/login and browser changes;
the client keeps only a small per-user paint cache that is cleared on sign-out.
Every successful change publishes an `appearance.changed` event to the owner's
other sessions (`{reason, originSessionId, appearance}`).

## Desktop session (per user)

The windows an account has open. The desktop saves the session shortly after
every change (opening, moving, resizing, minimizing, maximizing, snapping,
focusing, closing, an app moving to another folder or page) and right away
when the page is hidden or closed. It opens the same windows when it starts,
so a reload, another tab or another device shows them again. Phones show every
window full screen but keep the desktop places. Each account reads and writes
only its own session; deleting the account deletes it.

Pages that are open at the same time stay in sync: every save is published to
the account's pages as a `desktop.session` event (`{session, updatedAt,
origin}`), and they open, move, restack and close windows to match.
`updatedAt` is the session's version and grows with every save, even two in
the same millisecond. A page sends a random id of its own in the
`X-RAST-Desktop` header (1–64 letters, digits, `-` or `_`; echoed as `origin`,
otherwise `null`) and ignores its own saves. A page shows a session only when
it is newer than the one it has, and loads the session again after its
realtime stream was interrupted.

| Method | Path | Body / Response |
| --- | --- | --- |
| GET | `/api/desktop/session` | `{session, updatedAt}`; `session` is `null` until the desktop saved one (or when a saved one cannot be read) |
| PUT | `/api/desktop/session` | `{version: 1, windows: [{key, appId, params?, rect: {x,y,w,h}\|null, state, minimized}], focused: key\|null, stage: {w,h}\|null}` -> `{updatedAt}`; replaces the session and publishes `desktop.session` |

`windows` are listed from the bottom of the stack to the top (at most 16).
`key` is the window's id in the session and `appId` the application (both 1–64
letters, digits, `-` or `_`, keys unique). `params` is where the app was, in the
shape the app accepts when it opens: `{path}` or `{section: "trash"}` (File
Station), `{tab}` (Control Panel), `{view?, package?}` or `{app}` (App Center),
`{view, container?}` (Docker). At most 4 KiB per window. `view` (optional)
is what is inside the window: `{scroll?: [{path, x, y, ratio, width}],
fields?: [{field, value}]}`. `path` and `field` name a scroll area and a text
field by where they are in the window (at most 512 bytes); `x`/`y` are pixels
for an area `width` pixels wide and `ratio` (`0..1`) how far down it is, used
on screens of another width. `fields` holds text typed into the window's text
fields and not saved yet; the desktop never includes password, one-time-code
or card fields, or the Terminal. At most 32 scroll
areas, 64 fields, 64 KiB per field and 192 KiB per window. `dialogs`
(optional, at most 4) are the dialogs open in the window: `[{name, params?,
view?}]`, where `name` is the app's name for the dialog (1–64 letters, digits,
`-` or `_`), `params` what it is about, in the shape the app opens it with
(at most 4 KiB, e.g. `{folder}` for File Station's New folder), and `view` the
text typed in it (as above). The app opens them again with that text.
The session's own `dialogs` (optional, same shape and limits) are dialogs of
the desktop itself, outside any window; today only `{"name": "sign-out"}`.
`rect` is the position and size when the window is neither maximized nor
snapped, in desktop pixels
(`null`: the default place). `state` is `normal|maximized|left|right`. Unknown
fields, invalid values and a `focused` key that is not in `windows` are `400`.



## Users, groups and access policy (admin)

NAS-style groups with per-group shared-folder and application rules. Precedence:
explicit **No Access** (user or any group) wins; otherwise the strongest grant
wins (`write` includes `read`); when no rule grants anything the legacy
`share_members` ACL decides (there is no implicit owner grant), so upgraded
installations keep their v0.1.x access. Personal homes keep ownership rules; administrators bypass
folder policy, and group permissions never grant administrator capabilities.

Folder rules: `inherit | none | read | write`. Application rules:
`inherit | none | allow` for ids `files`, `applications`, `monitor`, `backup`,
`logs`, `controlpanel`, `packages` (group `allow` for Docker/Backup is read-only
status metadata: no env values, logs, archive downloads or restore guide;
deploy/config/mutations remain admin-only; for App Center it lets the
group manage packages, except approving a new GitHub source). Folder rules reference shared
folders by stable id (`shareId`); `shareName` is accepted on input and always
returned with the current name.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/groups?page=&perPage=&q=` | `{items:[{id,name,description,memberCount,folderRuleCount,appRuleCount,createdAt,updatedAt}],page,perPage,total}` |
| POST | `/api/groups` | `{name, description?, members:[userId], folderRules:[{shareId?,shareName?,rule}], appRules:[{appId,rule}]}` → GroupDetail |
| GET | `/api/groups/{id}` | GroupDetail with `members`, `folderRules`, `appRules` |
| PUT | `/api/groups/{id}` | same body; replaces the sets in one save; stable id across rename |
| DELETE | `/api/groups/{id}` | `{deleted,groupId,affectedUsers,affectedFolderRules,affectedAppRules,retained}`; users/folders/files are kept |
| GET | `/api/groups/{id}/members?q=&page=&perPage=` | searchable member page incl. deactivated accounts: `{items:[{userId,username,displayName,role,active}],page,perPage,total,inactiveTotal}` |
| GET | `/api/groups/{id}/impact` | deletion preview per member: `{members,folderRules,appRules,users:[{userId,username,displayName,active,changes:[{kind,resourceId,resource,before,after}]}],evaluated,truncated,retained}` |
| GET | `/api/users?q=&active=all\|active\|inactive` | items additionally expose `groups:[{id,name}]` and `groupIds` |
| GET | `/api/users/{id}/groups` | `{groupIds, groups:[{id,name}]}` |
| PUT | `/api/users/{id}/groups` | `{groupIds}` (atomic replace) |
| GET | `/api/users/{id}/access-rules` | direct user overrides: `{folderRules,appRules}` |
| PUT | `/api/users/{id}/access-rules` | replace direct overrides (explicit deny/grant) |
| GET | `/api/users/{id}/effective-access?q=&level=&page=&perPage=` | evaluator explanation: `{user,groups,folders:[{shareId,shareName,path,level,sources,fallback,conflict?}],foldersTotal,foldersAll,page,perPage,levelCounts,apps:[...]}`; `fallback` is `admin`, `explicit`, `legacy-acl` or `none` |
| GET | `/api/access/me` | caller's own effective access, same query (hidden shares omitted) |

`GET /api/auth/me` includes `permissions: {apps: {<id>:{allowed,readOnly,label,installed}},
groups:[{id,name}]}` used by the launcher. Live updates: `group.changed`
(admin, `{reason,groupId}`) and `access.changed` (user-scoped,
`{reason,groupId?,userId,changedBy}`); SSE events are additionally filtered by
the account's current application access. Audit actions: `group.create`,
`group.update`, `group.members_update`, `group.permissions_update`,
`group.delete`, `user.groups_update`, `user.access_update`.

## Realtime events and live logs

`GET /api/events` is an authenticated SSE stream scoped server-side:

* `hello` first frame: `{seq, ts, userId, admin, sessionId, version}`,
* filtered domain events (see `docs/REALTIME.md` for the catalogue and
  authorization scopes; clients only receive events they may see),
* `ping` every 15 s (staleness detection),
* `resync` if the server-side broadcast buffer lagged; clients then fetch a
  fresh authorized snapshot,
* `session.revoked` followed by the stream closing when the session expires,
  is revoked, the account is disabled or its role changes.

The SSE `id` is a process-wide monotonic sequence number; clients drop
duplicates, detect gaps and reconcile. Credentials stay in the cookie; tokens
never appear in the event URL.

| Method | Path | Notes |
| --- | --- | --- |
| GET | `/api/events` | authenticated event stream (admin and user scope filtering) |
| GET | `/api/apps/{id}/logs/stream?tail=200` | admin-only SSE log stream; bounded ring buffer, `app.logs` events with `{appId, lines:[{ts,stream,message}], reset?}`; the session and active-admin status are revalidated before every poll |

Event kinds include `monitor`, `file.changed`, `file.quota`, `files.resync`,
`job.*`, `app.changed`, `app.logs`, `docker.changed`, `backup.changed`,
`audit.created`, `user.changed`, `settings.changed`, `appearance.changed`,
`package.changed`, `package.catalog`, `ai.delta`, `ai.message`,
`ai.conversation`, `ai.config`.

## Conventions for implementers

* Authorisation is checked **server-side** on every object. Hiding UI is never
  a control.
* Filesystem handlers must resolve paths inside the allowed roots only, reject
  `..`, and open with `O_NOFOLLOW` semantics where applicable.
* Any long operation returns a `jobId`; the UI follows `job.*` SSE events.
* Audit every mutation with `audit::record`.
