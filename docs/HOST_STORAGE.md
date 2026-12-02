# Host Storage (admin-only)

Implements Tahap 0–2 of
`RAST-ADMIN-HOST-MANAGEMENT-ARCHITECTURE` (the Hermes research doc): a
read-only host inventory, an admin-only Host Files browser, and writes on
admin-approved data roots. Tahap 3 (mount/unmount via a privileged helper)
and Tahap 4 (partition/format/pool) are **not** implemented yet — see
[What is not implemented yet](#what-is-not-implemented-yet).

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
`managed_mounts` next to the observed mount table. Nothing here mounts or
unmounts anything.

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
  `delete` (`delete` needs `confirm: true` and is permanent; there is no
  cross-volume trash for host files yet). Copy/move across volumes is
  copy+verify-by-rename; directory copies are capped at 1.000 entries;
  symlinks are never followed.

Every mutation is audited (`hostfile.*`, `hostroot.*`) with actor, path
and outcome.

## Security model

- **Admin only, enforced in the backend.** Every route extracts
  `AdminUser`; the desktop hiding the apps is not the access control.
  Non-admin accounts get 403 and learn nothing about host paths.
- **The server stays unprivileged** (`User=rast`). This feature only reads
  the host (mount table, sysfs, `/dev/disk`) and the files under approved
  roots. No new root helper is introduced.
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
- **Read-write is narrow.** `read-write` is refused for the host root
  itself, for system directories (`/etc`, `/usr`, `/boot`, `/var`, `/bin`,
  `/sbin`, `/lib`, `/lib64`, `/opt`), for pseudo-filesystems (`/proc`,
  `/sys`, `/dev`, `/run`), and for RAST's own `data_dir`/`storage_dir`
  (those stay managed by File Station). Host Files never `chown`s anything.

## What is not implemented yet

- **Tahap 3 — mount/unmount existing filesystems.** Needs the separate
  privileged helper (`rast-storage-helper.service`, typed Unix socket,
  allowlist operations), the job flow (`queued → preflight →
  awaiting_confirmation → applying → verified → succeeded/failed`) and
  reboot reconciliation. The `managed_mounts` and `storage_operations`
  tables already exist as its journal; no endpoint mounts anything today.
- **Tahap 4 — partition/format/pool.** Same helper, plus step-up
  authentication, typed confirmation, and recovery tests per backend
  (mergerfs is not RAID; Btrfs/LVM have their own failure semantics).
- **Tahap 5 — CasaOS coexistence/migration.** Read-only reporting of
  CasaOS mounts, Compose stacks and AppData paths; no importer yet.
- Host trash, archive extract, and sharing a host subfolder to RAST users
  via `share_locations` (see the proposal §7).

## Database

Migration `0032_host_storage.sql` (additive):

- `host_roots(id, label, path UNIQUE, mode, mount_point, filesystem_uuid, created_by, created_at, updated_at)`
- `managed_mounts(id, filesystem_uuid, partition_uuid, device_wwn, last_device_path, mount_point UNIQUE, filesystem_type, mount_options, desired_state, created_by, created_at, updated_at, last_error)`
- `storage_operations(id, actor_user_id, operation, target_identity, request_summary, state, idempotency_key UNIQUE, confirmation_hash, created_at, started_at, finished_at, result_code, safe_error)`
