# Host Storage (admin-only)

Implements Tahap 0–3 of
`RAST-ADMIN-HOST-MANAGEMENT-ARCHITECTURE` (the Hermes research doc): a
read-only host inventory, an admin-only Host Files browser, writes on
admin-approved data roots, and mount/unmount of existing filesystems as
jobs through a privileged helper. Tahap 4 (partition/format/pool) is
**not** implemented yet — see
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
  `delete` (`delete` needs `confirm: true` and is permanent; there is no
  cross-volume trash for host files yet). Copy/move across volumes is
  copy+verify-by-rename; directory copies are capped at 1.000 entries;
  symlinks are never followed.

Every mutation is audited (`hostfile.*`, `hostroot.*`) with actor, path
and outcome.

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
- **Read-write is narrow.** `read-write` is refused for the host root
  itself, for system directories (`/etc`, `/usr`, `/boot`, `/var`, `/bin`,
  `/sbin`, `/lib`, `/lib64`, `/opt`), for pseudo-filesystems (`/proc`,
  `/sys`, `/dev`, `/run`), and for RAST's own `data_dir`/`storage_dir`
  (those stay managed by File Station). Host Files never `chown`s anything.

## What is not implemented yet

- **Tahap 4 — partition/format/pool.** Same helper, plus step-up
  authentication, typed confirmation, and recovery tests per backend
  (mergerfs is not RAID; Btrfs/LVM have their own failure semantics).
- **Tahap 5 — CasaOS coexistence/migration.** Read-only reporting of
  CasaOS mounts, Compose stacks and AppData paths; no importer yet.
- Host trash, archive extract, and sharing a host subfolder to RAST users
  via `share_locations` (see the proposal §7).

## Database

Migration `0034_host_storage.sql` (additive):

- `host_roots(id, label, path UNIQUE, mode, mount_point, filesystem_uuid, created_by, created_at, updated_at)`
- `managed_mounts(id, filesystem_uuid, partition_uuid, device_wwn, last_device_path, mount_point UNIQUE, filesystem_type, mount_options, desired_state, created_by, created_at, updated_at, last_error)`
- `storage_operations(id, actor_user_id, operation, target_identity, request_summary, state, idempotency_key UNIQUE, confirmation_hash, created_at, started_at, finished_at, result_code, safe_error)`
