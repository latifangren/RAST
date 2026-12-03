# RAST CasaOS Phase 5 — Live Baseline

Read-only baseline captured 2026-12-03 05:24 WIB on the development host. This is an inventory snapshot, not a verified backup and not authorization to cut over services.

## Service state

| Service | State |
|---|---|
| RAST | active |
| Docker | active |
| Samba (`smbd`) | active |
| CasaOS | active |

All services were left running.

## Docker containers

Only non-secret metadata was collected; environment values were not read.

| Container | Image | Compose project | Published ports | Bind/volume mounts |
|---|---|---|---|---|
| earnapp | `ghcr.io/xterna/earnapp:latest` | none | none | Docker volume to `/etc/earnapp` |
| alist | `xhofe/alist:latest` | `alist` | `5244/tcp` | `/` → `/host` (read/write); `/DATA/AppData/alist/data` → `/opt/alist/data` |
| webdav | `ugeek/webdav:amd64` | `webdav` | `5005/tcp` | `/mnt/hdd2_HDD-1/WebDav` → `/media` |
| cloudflared | `wisdomsky/cloudflared-web:latest` | `cloudflared` | none | `/DATA/AppData/casaos-cloudflared/config` → `/config`; Docker volume → `/root/.cloudflared` |
| honeygain-pot | `ghcr.io/xterna/honeygain-pot` | `honeygain` | none | none |
| honeygain-1 | `honeygain/honeygain` | `honeygain` | none | none |
| dockhand | `fnsys/dockhand:latest` | `big-bear-dockhand` | `3003/tcp` | `/DATA/AppData/big-bear-dockhand/data` → `/app/data`; `/var/run/docker.sock` → `/var/run/docker.sock` |

## Storage and app data

- `/DATA` resolves to `/dev/sda2` mounted at `/` (ext4); it is not a separate mount.
- `/mnt/hdd2_HDD` also resolves to `/dev/sda2` mounted at `/`.
- `/mnt/hdd2_HDD-1` is `/dev/sdb1`, mounted read/write at that path (ext4).
- `/DATA/AppData` has 19 immediate app directories and `du -sb` reported 1,265,174,354 bytes. `du` emitted permission errors for data under `alist`, `anaconda3`, `multica`, `blinko`, and `9router-go`; the size is therefore incomplete.
- Available bytes on the root filesystem: 26,243,764,224. `df` resolves both `/DATA` and `/mnt` to `/`.

## Samba configuration observation

The active CasaOS include config defines six shares. All six are configured `read only = No`, `guest ok = Yes`, and `force user = root`; share paths include `/mnt`, `/home/ubuntu`, `/mnt/hdd2_HDD`, and `/mnt/hdd2_HDD-1`. This is source-config metadata only; no Samba settings were changed.

## Phase 5 gates and blockers

- `GET /api/admin/storage/casaos` against `127.0.0.1:7777` returned HTTP 404 `Not found`; the running RAST service does not expose this endpoint at that address/build. No authenticated inventory API result is available yet.
- No adoption POST was attempted. `/mnt/hdd2_HDD-1` is a real non-`/DATA` mount candidate, but adoption cannot be exercised until the endpoint is served by the running build and authorization is available.
- No `/DATA/AppData` or Compose backup was made. The inventory read reported permission errors, so a complete backup and content verification require a privileged, explicitly scoped backup path.
- The running container set includes broad or privileged access patterns (`/` read/write for Alist and Docker socket for Dockhand); compatibility/adoption must retain a per-app preview and explicit operator decision.

## Verification record

- `systemctl is-active rast docker smbd casaos.service`: all returned `active`.
- `docker ps` and filtered `docker inspect`: 7 running containers; no environment values collected.
- `findmnt`: confirmed mount sources above.
- `cargo check --tests`: passed for the current working tree.
- Working tree already contained unrelated/in-progress edits before this baseline was created; they were preserved.
