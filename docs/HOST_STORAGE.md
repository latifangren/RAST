# Host Storage (admin-only)

Implements Tahap 0–5 of
`RAST-ADMIN-HOST-MANAGEMENT-ARCHITECTURE` (the Hermes research doc): a
read-only host inventory, an admin-only Host Files browser, writes on
admin-approved data roots, mount/unmount of existing filesystems as
jobs through a privileged helper, format / partition-create /
partition-delete as confirmed jobs through the same helper, a
read-only CasaOS coexistence report with a Compose import preview, and
the staged, gated Tahap 5 step-2 ownership transition (mount adoption,
app import, autostart handover; CasaOS removal itself is gated and not
implemented — see
[What is not implemented yet](#what-is-not-implemented-yet)).
Pool creation is deliberately out of scope (proposal §14.3: no pool
until recovery is defined).

## What exists

### Tahap 0 — read-only inventory

`GET /api/admin/storage/inventory` (admin only) returns a live snapshot:

- `devices`: block devices from `/sys/block` (model, vendor, size,
  removable, read-only, serial, WWN) with partitions (filesystem, UUID,
  partition UUID, mount point). Loop/ram/zram devices are skipped.
- `mounts`: the kernel mount table from `/proc/self/mountinfo` (source,
  mount point, filesystem, options, read-only flag, pseudo flag) with
  capacity from `sysinfo` (same source as the monitor).
- `rast`: RAST's own `data_dir` / `storage_dir` and their capacity, for
  context next to the host mounts.

`GET /api/admin/storage/mounts` returns the desired mount state stored in
`managed_mounts` next to the observed mount table, plus whether the storage
helper is answering (`helper.available`).

The **Storage Manager** desktop app (admin only) renders this inventory:
RAST volumes, mounted volumes (pseudo/container mounts hidden, counted),
and drives with their partitions.

### Tahap 1 — Host Files (read-only browsing)

`GET /api/admin/files/roots` returns the roots:

- `host` — the host filesystem `/`, read-only (built-in).
- `rast` — RAST's `storage_dir`, read-only (built-in).
- Registered roots from the `host_roots` table, each with a live `status`:
  `ok`, or `degraded` when the device/mount it was approved on is gone or
  its identity changed.

`GET /api/admin/files/entries?rootId=…&path=…` lists one directory
(paginated, directories first). `GET /api/admin/files/download?rootId=…&path=…`
streams one regular file.

The **Host Files** desktop app (admin only) browses these roots. File
Station is untouched: user accounts still only see their home and shared
folders, and no host path ever appears in `/api/files/roots`.

### Tahap 2 — writes on approved data roots

An administrator registers a root with `POST /api/admin/files/roots`
`{label, path, mode}`. Registration records the covering mount point and
filesystem UUID at approval time. `DELETE /api/admin/files/roots/{id}`
unregisters a root (never its data).

Writes are available only on `read-write` roots, through:

- `POST /api/admin/files/upload?rootId=…&path=…&name=…` — streamed upload,
  written to a temp file in the same directory and renamed, so a failed
  upload never leaves a partial file.
- `POST /api/admin/files/actions` — `mkdir`, `rename`, `copy`, `move`,
  `trash`, `delete`, `extract` (`trash` needs `confirm: true` and moves
  the entry into the root's `.rast-trash`; `delete` needs `confirm: true`
  and is permanent; `extract` unpacks a zip/tar/tar.gz archive into a new
  directory). Copy/move across volumes is
  copy+verify-by-rename; directory copies are capped at 1.000 entries;
  symlinks are never followed.

### Archive extract (proposal §7)

`extract` (in `POST /api/admin/files/actions`) unpacks a `.zip`, `.tar`,
`.tar.gz` or `.tgz` file into a new directory next to the archive — named
after the archive by default (`backup.zip` → `backup/`), or `name` when
given. The destination must not exist yet (409 otherwise). Extraction
reuses the hardened package extractor (zip-slip refusal, nothing ever
written through a link, files 0644 / directories 0755), with a host-side
prescan that enforces the stricter host rules: at most 10.000 entries, at
most 1 GiB total, and no symbolic or hard links at all. A failed
extraction removes the destination directory, so no partial tree is left
behind.

### Host trash (proposal §7)

Deleting a host file no longer has to be permanent. `trash` (in
`POST /api/admin/files/actions`) moves a file or directory into the hidden
`.rast-trash` directory at the root of its host root — the same volume, so
trashing is a same-filesystem rename, never a silent cross-volume copy —
and records the original path in `host_trash` (migration `0036`).

- `GET /api/admin/files/trash?rootId=…` lists trashed items (newest
  first, with `exists` when the stored item is gone from disk).
- `POST /api/admin/files/trash/{id}/restore` moves the item back to its
  original path (409 when something already occupies that path; missing
  parents are recreated).
- `POST /api/admin/files/trash/{id}/delete` (with `confirm: true`)
  permanently deletes one trashed item — the hard delete, and the only
  place it happens from the UI.
- `POST /api/admin/files/trash/empty` (with `confirm: true`) purges the
  whole trash of a root and drops the `.rast-trash` directory.

The trash directory never shows up in a root listing, and normal file
operations refuse paths inside it. Unregistering a root keeps its trash
rows (root ids are never reused), so re-registering the same path brings
the trash view back.

Every mutation is audited (`hostfile.*`, `hostroot.*`) with actor, path
and outcome.

### Share a host subfolder (proposal §7)

An administrator can bind an existing shared folder to a subfolder of a
registered host root, so the share serves host files to its members
instead of its RAST storage container:

- `POST /api/admin/files/share-locations`
  `{shareId, rootId, relativePath}` — one binding per share; re-binding
  replaces it. `relativePath` is relative to the host root (empty means
  the root itself); `..`, backslashes and empty components are refused.
  The root must be a registered, non-degraded root — the built-ins
  (`host`, `rast`) are never bindable — and the subpath must resolve to
  a real directory under it, through the same symlink-refusing resolver
  the file API uses (409 when the share or path is missing, 404 for an
  unknown share or root).
- `GET /api/admin/files/share-locations` lists all bindings (admin-only;
  host paths are never exposed to non-admin accounts).
- `DELETE /api/admin/files/share-locations/{shareId}` unbinds a share;
  it serves its container again. Deleting the share or unregistering
  its root drops the binding automatically (FK cascade, migration
  `0037`).

The share ACL is evaluated first, exactly as for unbound shares: a
non-member still gets 404, so the binding leaks nothing about the host
path. A read-only host root caps the share permission to read, and the
per-user upload quota does not apply to host folders — uploads into a
bound share are not reserved against a quota, so the admin UI says so
explicitly.

### Tahap 3 — mount/unmount existing filesystems

Mounts run as jobs through a privileged helper. The web server never
mounts anything itself.

**Helper.** `rast-storage-helper.service` runs `rast storage helper` as
root and listens on a Unix socket (`/run/rast-storage/helper.sock`,
override with `RAST_STORAGE_HELPER_SOCKET`). Only the RAST service
account (and root) may connect: the socket directory and socket belong to
its group and every connection's peer uid is checked, as in the terminal
helper. Enable it with `sudo rast storage enable`, check it with
`rast storage status` (also shown by `rast doctor`). The helper accepts
only three typed operations — `status`, `mount-existing`,
`unmount` — as one JSON line each, and answers with one JSON line.

**What the helper enforces, again, on its own side:** the source is
always resolved from `/dev/disk/by-uuid/<uuid>` at call time and must be
a block device; its filesystem type and UUID are read back with `blkid`
(fixed argv, no shell) and must match the request and the allowlist
(`ext4`, `xfs`, `btrfs`, `vfat`, `exfat`); the mountpoint is always
exactly `/mnt/<name>`, must be an existing empty directory (created by
the helper when missing) and must not be a symlink or already a
mountpoint; the source must not already be mounted. Mounts always use
`noexec`, `nosuid`, `nodev`; the request may add `noatime`/`relatime`
and choose read-only (the default) or read-write. After mounting, the
helper verifies the mount table before answering. Unmount refuses when
child mounts exist below the mountpoint, and reports `mount_in_use`
when the kernel says the device is busy.

**Jobs.** `POST /api/admin/storage/mounts`
`{filesystemUuid, mountPoint, readOnly, options}` creates a row in
`storage_operations` and returns `202` with the operation and a preview
(source UUID, mountpoint, filesystem, options). A background task runs
it through `queued → preflight → applying → verified → succeeded /
failed`: preflight re-derives the filesystem from the live inventory and
checks conflicts (mountpoint taken, device already mounted, another
managed mount for the same point or UUID), the helper mounts, and the
server verifies the mount table before marking success. `POST
/api/admin/storage/mounts/{id}/unmount` creates an unmount job the same
way. `GET /api/admin/storage/operations/{id}` (and `GET
/api/admin/storage/operations`) reports state; every transition publishes
a `storage.operation` event to administrators, and the terminal outcome
is audited (`hoststorage.mount` / `hoststorage.unmount`) with actor,
target identity and operation id. Repeating the same request while its
operation is live returns the same operation (idempotency key); after a
failure a retry creates a new one.

**Managed mounts and Host Files.** A successful mount records the desired
state in `managed_mounts` and registers the mountpoint as a Host Files
root, with the mode matching the mount (read-only mounts stay
read-only). A successful unmount sets the desired state to `unmounted`
and removes that root. The Storage Manager app shows managed mounts with
their observed state (`mounted` / `degraded` / `missing`) and offers
Mount (on unmounted partitions) and Unmount buttons; both are disabled
while the helper is off.

**Reboot reconciliation.** At startup the server marks any non-terminal
operation `failed` ("interrupted by restart"), then re-checks every
`desired_state = 'mounted'` row: already mounted with the right UUID
stays as is, a missing device is left `degraded` (with `last_error`),
and a present-but-unmounted device is re-mounted as a new job. Nothing
is ever formatted, repaired or deleted automatically.

**Residual risks.** The helper runs as root because `mount(2)` needs
`CAP_SYS_ADMIN`; its systemd unit keeps `NoNewPrivileges`, `PrivateTmp`,
`ProtectSystem=full` and an `AF_UNIX`-only address family. A device
swapped between the helper's `blkid` check and the `mount(2)` call would
still be caught by the post-mount verification (source device
comparison). The live `mount(2)` success path is not verifiable in a VM
without loop devices; it is covered by unit tests, by the helper
protocol test (`tests/storage_helper.rs`) and by the smoke script's
negative cases, and must be exercised once on real hardware (see
`tests/host-storage-smoke.sh`, which runs the full mount/unmount cycle
when a loop device exists).

### Tahap 4 — format / partition-create / partition-delete

These are the only operations that destroy data, so they are the only
ones with a second gate: a preview, a one-shot confirmation token and a
step-up.

**Flow.** `POST /api/admin/storage/operations`
`{operation: "format" | "partition-create" | "partition-delete", ...}`
validates the request against the live inventory (the target must exist,
must not be mounted, must not be on the system disk, must not be a
managed mount or a Host Files root) and creates a row in
`storage_operations` in state `awaiting_confirmation`, returning `201`
with the operation, a preview (device, partition, size, current
filesystem, the new filesystem or size, and what will be destroyed),
the one-shot confirmation token (shown once — only its SHA-256 hash is
stored), the word the UI asks the admin to type (the target path), the
step-up method (`totp` when the admin has 2FA, otherwise `password`)
and the expiry (15 minutes). `POST
/api/admin/storage/operations/{id}/confirm` `{confirmation, totp? |
password?}` checks the token and the step-up, then moves the operation
to `queued` and spawns the runner; `POST .../cancel` closes it without
running anything. Every confirm call counts as an attempt: at 5 failed
attempts the operation is failed (`confirmation_locked`), so a stolen
session cannot brute-force the token or the TOTP step-up. A restart
fails every non-terminal operation, including unconfirmed ones.

**Format.** `mkfs.<fs>` for `ext4`, `xfs`, `btrfs`, `vfat` or `exfat`
(the same allowlist as mounting), with an optional label (per-filesystem
length limit). The helper re-verifies the partition identity from the
disk itself (size, PARTUUID, filesystem UUID, disk serial), refuses a
mounted target, runs `mkfs` with fixed argv, then reads the new
filesystem and UUID back with `blkid` before answering. The runner
verifies the result against a fresh inventory.

**Partition-create.** One Linux-filesystem partition in the largest
free gap of a partitioned disk (`sfdisk`, fixed argv, script on stdin).
The disk must have a GPT or MBR table (MBR refuses a disk with 4
primaries or an extended partition), must not be the system disk or
read-only, and the size must be a whole number of MiB that fits the
largest gap at a 1 MiB boundary. The new partition is found again by
its start sector after `sfdisk` rewrites the table.

**Partition-delete.** `sfdisk --delete` after the same identity and
mounted/system/managed checks as format. The runner verifies the
partition is gone from a fresh inventory and removes any stale
managed-mount or Host Files row for it.

**Pool creation is out of scope** (proposal §14.3): no pool is created
from the UI until capacity simulation, degraded status, disk
replace/recovery, member removal, backup preflight and recovery tests
are defined per backend. Existing pools (mergerfs, multi-device Btrfs)
already show up as mounts in the inventory.

**Residual risks.** `sfdisk` and `mkfs.*` must be installed on the host
(`util-linux` and the filesystem tools); a missing binary is reported
as `tool_missing` with the binary name. The live format/partition
cycle is not verifiable in a VM without loop devices — it is covered
by unit tests (including the `sfdisk --dump` parser), by the helper
protocol test and by the smoke script's negative cases, and the smoke
script runs the full cycle when a loop device and `sfdisk` exist.

### Tahap 5 — CasaOS coexistence report + Compose import preview (step 1)

Read-only. The long-term goal of this fork is to replace CasaOS, but
the proposal (§12) orders the work: observe first, map second, move
ownership only after the report and the importer are stable, and never
delete CasaOS or move `/DATA` until backup and rollback are verified
separately. This step implements the first two; ownership transition,
dashboard/app-metadata/autostart migration and CasaOS removal are not
implemented yet.

**Report.** `GET /api/admin/storage/casaos` returns CasaOS detection
(`/DATA/AppData` present as a directory), the AppData inventory (one
entry per installed app with its Compose file, if any), every observed
mount with an inferred owner (`casaos` for mounts under `/DATA`,
`rast` for mounts under RAST's own dirs or in `managed_mounts`,
`system` for `/`, `/boot`, `/boot/efi`, `unknown` otherwise — the
report never guesses), whether `/DATA` is a mountpoint of its own
(on the user's server it is a directory on the root filesystem, not a
mount), and host-port conflicts (a port published by two CasaOS apps,
or by a CasaOS app and RAST's own bind port).

**Compose mapping.** For each app with a Compose file, the privileged
Docker worker runs `docker compose config --format json` — read-only,
nothing is started — through a new `compose-inspect` worker op that
only ever reads files under `/DATA/AppData` (the worker re-checks the
path after resolving symlinks). The server maps the normalized
document into services, images, published ports, volumes and
environment variable **names**: values are dropped at extraction time
because `docker compose config` interpolates the app's `.env`, so
values may be secrets. The preview also notes what a RAST-managed
import would have to change: bind mounts from outside the app
directory, host networking, privileged services, external named
volumes, services that build from a local Dockerfile instead of an
image. `GET /api/admin/storage/casaos/apps/{app}` returns the same
preview for one app on demand.

**Degradation.** When the Docker worker is disabled or down, the
report still returns: detection, AppData listing and mount ownership
never need Docker, and each app records `mappingSkipped` instead of
failing the whole report. A bad Compose file is a per-app
`mappingError`, not a report failure. The live mapping path is not
verifiable in a VM without CasaOS or Docker — it is covered by unit
tests over sample normalized documents, by the worker protocol test
for the path validation, and by the smoke script's negative cases
(report with no CasaOS, non-admin 403, unknown app 404, traversal
400); the first real mapping must be observed on the user's Ubuntu
server.

### Tahap 5 step 2 — ownership transition, staged and gated

The transitions that are safe to make explicit, plus the gates for the
one that is not. Nothing here takes over `fstab`, systemd units or
Docker binds automatically, and nothing deletes CasaOS or moves `/DATA`.

**Mount adoption.** `POST /api/admin/storage/casaos/mounts/adopt`
`{mountPoint}` records an observed CasaOS-owned mount as a RAST
managed mount (desired state `mounted`, through the Tahap 3 row).
No mount syscall happens — the mount is already there — and from then
on startup reconciliation keeps it and the report calls it
RAST-owned. Refused: mounts that are not observed (404), not
CasaOS-owned (400), pseudo filesystems (400), mounts without a
filesystem UUID (400 — identity is mandatory), and `/DATA` itself
(400 — the core data dir stays put until backup and rollback are
verified). Adopted options are the observed mount options filtered to
the Tahap 3 allowlist (`noatime`, `relatime`).

**App import.** `POST /api/admin/storage/casaos/apps/{app}/import`
records the app's Compose mapping as a metadata-only row
(`casaos_app_imports`, migration `0038`). Nothing is started: the
record holds the mapping only, and the autostart decision stays with
CasaOS until an explicit handover. Import refuses an app (or slug)
that is already imported, and a slug that collides with a
RAST-managed app — never overwrites, never auto-renames.
`GET /api/admin/storage/casaos/imports` lists imports;
`DELETE /api/admin/storage/casaos/imports/{id}` deletes the metadata
record only. The report carries the imports and the adopted
mountpoints, and the CasaOS Migration UI shows them with Adopt /
Import buttons.

**Autostart handover.** `POST /api/admin/storage/casaos/imports/{id}/handover-autostart`
`{confirm: true}` records that the autostart decision for one
imported app moved from CasaOS to RAST. It refuses without
confirmation, when the app's ports conflict with RAST or another app,
and when the handover already happened. No container is started or
stopped: RAST has no autostart engine, so the handover is the
operator's attestation that CasaOS autostart for the app is off.
`.../revert-autostart` (`{confirm: true}`) hands the decision back.
Both are audited (`casaos.app.autostart.handover` /
`casaos.app.autostart.revert`).

**CasaOS removal — not implemented, gated.** `GET /api/admin/storage/casaos/removal-readiness`
lists every gate and its state: verified backup of `/DATA`, rollback
path, CasaOS mounts adopted (besides `/DATA` itself), CasaOS apps
imported and handed over, `/DATA` untouched, explicit confirmation.
`POST /api/admin/storage/casaos/remove` `{confirm: true, typed:
"casaos"}` evaluates the gates and refuses with 409 (naming the unmet
gates) until all pass — and even then refuses, because the final
removal step itself is pending: no RAST backup scope covers `/DATA`
(scopes are db, config, users, apps, system), and no CasaOS
reinstall/rollback path exists. The removal endpoint exists so the
refusal — and what is missing — is inspectable instead of implicit.
The live adoption/import/handover paths are not verifiable in a VM
without CasaOS or Docker: they are covered by unit tests (import
roundtrip, slug collisions, autostart state moves, gate evaluation)
and by the smoke script's negative cases (adopt/import/handover
refusals, readiness gates, removal 409, non-admin 403); the first
real adoption and import must be observed on the user's Ubuntu
server.

## Security model

- **Admin only, enforced in the backend.** Every route extracts
  `AdminUser`; the desktop hiding the apps is not the access control.
  Non-admin accounts get 403 and learn nothing about host paths.
- **The server stays unprivileged** (`User=rast`). This feature only reads
  the host (mount table, sysfs, `/dev/disk`) and the files under approved
  roots. Mounting is delegated to the separate root helper
  (`rast-storage-helper.service`), which only performs the three typed
  operations above and re-validates every field; the web server never
  gains mount privileges itself.
- **Logical paths only.** Clients send a root id plus a `/`-absolute
  logical path. `..`, backslashes, NUL/control characters and absolute
  filesystem paths are rejected, and any symlink component is refused
  outright — see `src/host_storage::resolve_host_path`. There is no
  `openat2` dependency: refusing symlinks removes the traversal/TOCTOU
  path entirely.
- **Mount-identity check.** A registered root resolves as `degraded` when
  its directory is gone, its mount point changed, or its filesystem UUID
  changed; degraded roots refuse every operation instead of writing into
  the underlying directory of a missing disk.
- **Downloads read the checked inode.** A download resolves the path,
  then opens it with `O_NOFOLLOW` and confirms the descriptor is the
  same inode it checked (upstream `e916d19`): a name swapped for a
  symlink between the check and the open is refused instead of followed,
  and the stream is capped at the checked size so the body never exceeds
  the declared `Content-Length`. A swapped *parent* directory is not
  covered here, as in upstream — the resolver guards the components at
  resolve time.
- **Read-write is narrow.** `read-write` is refused for the host root
  itself, for system directories (`/etc`, `/usr`, `/boot`, `/var`, `/bin`,
  `/sbin`, `/lib`, `/lib64`, `/opt`), for pseudo-filesystems (`/proc`,
  `/sys`, `/dev`, `/run`), and for RAST's own `data_dir`/`storage_dir`
  (those stay managed by File Station). Host Files never `chown`s anything.

## What is not implemented yet

- **CasaOS removal (the final step of Tahap 5 step 2).** The readiness
  gates and the refusing endpoint exist, but the removal itself is
  pending a verified `/DATA` backup mechanism (no RAST backup scope
  covers host data) and a CasaOS reinstall/rollback path.

## Database

Migration `0034_host_storage.sql` (additive):

- `host_roots(id, label, path UNIQUE, mode, mount_point, filesystem_uuid, created_by, created_at, updated_at)`
- `managed_mounts(id, filesystem_uuid, partition_uuid, device_wwn, last_device_path, mount_point UNIQUE, filesystem_type, mount_options, desired_state, created_by, created_at, updated_at, last_error)`
- `storage_operations(id, actor_user_id, operation, target_identity, request_summary, state, idempotency_key UNIQUE, confirmation_hash, created_at, started_at, finished_at, result_code, safe_error)`
- `storage_operations.confirm_attempts` (migration `0035`): failed
  confirmation attempts for a destructive operation; at 5 the operation
  is failed (`confirmation_locked`) instead of allowing a brute-force of
  the token or the step-up.
- `share_locations` (migration `0037`): one binding per share
  (`share_id` PRIMARY KEY REFERENCES `shares(id)` ON DELETE CASCADE,
  `root_id` REFERENCES `host_roots(id)` ON DELETE CASCADE,
  `relative_path`, `created_by`, `created_at`).
- `casaos_app_imports` (migration `0038`): metadata-only CasaOS app
  imports (`id`, `app` UNIQUE, `slug` UNIQUE, `compose_path`,
  `mapping_json`, `autostart_state` CHECK IN (`casaos`,
  `handed_over`), `created_by`, `created_at`, `updated_at`).
