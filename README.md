<div align="center">

# RAST

### Resource Administration & Storage Toolkit

**Turn any Linux server into a fast, self-hosted web desktop — shipped as a single Rust binary.**

Manage files, monitor live metrics, run Docker Compose stacks, configure NAS-style permissions, open browser terminals, and install apps — all from one lightweight web UI with no Node.js or external database required on the server.

[![Fork CI](https://github.com/latifangren/RAST/actions/workflows/ci.yml/badge.svg?branch=dev-rastplus)](https://github.com/latifangren/RAST/actions/workflows/ci.yml)
[![Upstream release](https://img.shields.io/github/v/release/Enricko/rast?filter=v%2A&style=flat)](https://github.com/Enricko/rast/releases/latest)
[![Platforms](https://img.shields.io/badge/platforms-linux%20x86__64%20%7C%20aarch64-informational?style=flat)](docs/COMPATIBILITY.md)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg?style=flat)](LICENSE)
[![Last fork commit](https://img.shields.io/github/last-commit/latifangren/RAST/dev-rastplus?style=flat&color=10b981)](https://github.com/latifangren/RAST/commits/dev-rastplus)

**Upstream activity**

[![Stars](https://img.shields.io/github/stars/Enricko/rast?style=flat&color=eab308)](https://github.com/Enricko/rast/stargazers)
[![Forks](https://img.shields.io/github/forks/Enricko/rast?style=flat&color=3b82f6)](https://github.com/Enricko/rast/network/members)
[![Watchers](https://img.shields.io/github/watchers/Enricko/rast?style=flat&color=6366f1)](https://github.com/Enricko/rast/watchers)
[![Contributors](https://img.shields.io/github/contributors/Enricko/rast?style=flat&color=0ea5e9)](https://github.com/Enricko/rast/graphs/contributors)
[![Downloads (all time)](https://img.shields.io/github/downloads/Enricko/rast/total?style=flat&color=1b6d43)](https://github.com/Enricko/rast/releases)
[![Clones in the last 14 days](https://raw.githubusercontent.com/Enricko/rast/repo-stats/clones.svg)](#project-activity)
[![Repository views in the last 14 days](https://raw.githubusercontent.com/Enricko/rast/repo-stats/views.svg)](#project-activity)

[Upstream website](https://runrast.com) · [Build RAST+](CONTRIBUTING.md#development-setup) · [Screenshots](#screenshots) · [Features](#built-in-apps--capabilities) · [Changelog](CHANGELOG.md) · [Support upstream](#support)

</div>

<br />

![RAST Desktop](docs/screenshots/desktop.jpg)

> **RAST+ fork:** This repository builds on [upstream RAST](https://github.com/Enricko/rast) to replace CasaOS. `dev-rastplus` is the default development branch; changes are not planned for submission upstream. The release badge and prebuilt installer below are for upstream RAST, **not** RAST+. To test this fork, use the [development setup](CONTRIBUTING.md#development-setup) with throwaway directories.

---

## Why RAST?

- **Single binary, tiny footprint** — Written in Rust + Axum with embedded frontend assets and SQLite: the web server and the Docker worker are two small native processes.
- **Real desktop workflow in the browser** — Multi-window workspace, taskbar, pinned apps, mobile layout, light/dark themes, custom wallpapers, and live SSE synchronization across tabs and sessions.
- **NAS-grade access control** — Multi-group membership, shared-folder and app rules, per-user overrides with an **Effective Access** inspector, live revocation, and full audit logs.
- **Extensible via App Center** — Install verified language runtimes (Python, Go, Node.js, Rust, Java, .NET, Bun, Zig, and more) plus optional apps like **RAST AI** and sandboxed web apps (e.g., Craft apps) with direct **Open with** support from File Station.
- **Security-first defaults** — No default password, Argon2id hashing, isolated Docker worker process, and Sigstore keyless build-provenance attestations on every release.

---

## Screenshots

| | |
| :---: | :---: |
| **Login** | **File Station** |
| ![Login](docs/screenshots/login.jpg) | ![File Station](docs/screenshots/file-station.jpg) |
| **Dark Theme** | **App Center** |
| ![Dark Theme](docs/screenshots/dark-theme.jpg) | ![App Center](docs/screenshots/package-center-all.jpg) |
| **Personalize** | **Custom Wallpaper Crop** |
| ![Personalize](docs/screenshots/personalize.jpg) | ![Custom Wallpaper Crop](docs/screenshots/wallpaper-crop.jpg) |
| **Appearance Settings** | **Resource Monitor** |
| ![Appearance](docs/screenshots/control-panel-appearance.jpg) | ![Resource Monitor](docs/screenshots/resource-monitor.jpg) |
| **Users & Groups** | **Effective Access** |
| ![Users & Groups](docs/screenshots/user-groups-groups.jpg) | ![Effective Access](docs/screenshots/user-groups-effective-access.jpg) |

<p align="center">
  <strong>Mobile Layout</strong><br />
  <img src="docs/screenshots/mobile.jpg" alt="RAST Mobile Layout" width="320" />
</p>

---

## Built-in Apps & Capabilities

| App / Feature | What it does |
| --- | --- |
| **File Station** | Browse, upload, download, rename, copy, move, preview, and restore files with per-user homes, shared folders, quotas, and **Open with** integration for compatible apps. |
| **Applications** | Unified launcher for every app an account can access; drag and pin apps to the desktop or taskbar per account. |
| **Docker** *(optional)* | Deploy and manage Docker Compose stacks through an isolated administrative worker. Can be uninstalled in App Center. |
| **Resource Monitor** | Real-time CPU, memory, swap, disk, network, and container metrics. |
| **App Center** | Manage optional RAST apps, server components, verified runtimes from a signed catalog (Python, PHP, Go, Node.js, Rust, Java/Temurin, Kotlin, C/C++, Zig, .NET, Bun, Deno, Flutter/Dart, and more) with version switching and rollback, plus packages from GitHub Releases ([handoff](docs/package-center-handoff.md)). |
| **Terminal** | Multi-tab browser shells that persist across reloads — admin root shells (off by default until `sudo rast terminal enable`) and isolated per-user sandbox containers with no network ([details](docs/TERMINAL.md)). |
| **Users & Groups** | NAS-style groups with shared-folder and application rules, per-user direct overrides, Effective Access explanation, and live reauthorization. Group rules never elevate admin privileges. |
| **Control Panel & Appearance** | Manage profile, passwords, users, roles, quotas, storage paths, component health, wallpapers, light/dark/system mode, and 10 accent presets saved per account. |
| **Backup Center** *(optional)* | Consistent SQLite + configuration backups with schedules, retention policies, and restore guidance. Can be uninstalled in App Center. |
| **Activity Logs** | Auditable trail of every action — who, what, when, and result. |
| **Live Updates** | Single authenticated SSE stream per tab keeps files, apps, containers, backups, logs, and settings synchronized in real time — including changes made outside RAST. |

---

## Quick Start

**Upstream RAST only.** These commands do not install the RAST+ fork. For fork development, follow [CONTRIBUTING.md](CONTRIBUTING.md#development-setup).

**Requirements:** Linux (`x86_64` or `aarch64`) with `systemd`. See [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) for glibc versions. Docker is optional.

```bash
# 1. Install the latest prebuilt, checksum-verified binary
curl -fsSL https://github.com/Enricko/rast/releases/latest/download/install.sh | sudo sh

# 2. Create the first administrator (CLI only — there is no default password)
sudo -u rast rast user create-admin admin --password-stdin

# 3. Put 127.0.0.1:8720 behind your HTTPS reverse proxy and sign in
```

<details>
<summary>Inspect before running, dry-run, or verify Sigstore provenance</summary>

```bash
# Download and inspect the installer first
curl -fsSLO https://github.com/Enricko/rast/releases/latest/download/install.sh
less install.sh
sudo sh install.sh

# Preview what the installer will do without changing the system
curl -fsSL https://github.com/Enricko/rast/releases/latest/download/install.sh | sh -s -- --dry-run

# Enforce Sigstore build-provenance verification during install (requires gh CLI 2.49+)
curl -fsSL https://github.com/Enricko/rast/releases/latest/download/install.sh \
  | sudo sh -s -- --verify-attestation
```

</details>

The installer creates the `rast` service account, `/etc/rast/`, `/var/lib/rast/`, and `/srv/rast/`, installs `rast.service`, and binds to `127.0.0.1:8720`. See [docs/INSTALL.md](docs/INSTALL.md) for reverse proxy setup, flags, and release pinning.

---

## Lightweight & Hardened by Design

### Security Model

- **Strong authentication** — Argon2id password hashing (19 MiB, 2 iterations, 1 lane), login rate limiting, account lockout, and no public registration.
- **Session & CSRF protection** — Server-side sessions stored as SHA-256 hashes; `HttpOnly`, `Secure`, `SameSite=Lax` cookies; CSRF tokens required on every mutating request.
- **Filesystem isolation** — Server-enforced per-user home isolation with path-traversal and symlink-escape protection on every endpoint.
- **Privilege separation** — Docker operations run through a dedicated worker process (`rast-worker.service`); the web server never talks directly to the Docker socket.
- **Supply-chain provenance** — Every release publishes `SHA256SUMS` and keyless Sigstore build-provenance attestations.

See [SECURITY.md](SECURITY.md) for reporting vulnerabilities and [docs/audit-hardening-handoff.md](docs/audit-hardening-handoff.md) for the v0.3.0 security audit and verification suite.

---

## Project Activity

The upstream activity badges show the original RAST repository, not RAST+. They combine live GitHub stats with daily GitHub Traffic snapshots:

- **Stars, Forks, Watchers, Contributors, Last commit, Downloads:** Live badges via Shields.io backed directly by GitHub's public API. **Downloads** reflects cumulative GitHub release asset downloads across all published releases.
- **Clones (14d):** GitHub Traffic's rolling 14-day clone count (total and unique cloners), updated daily by GitHub Actions into the `repo-stats` branch.
- **Repo views (14d):** GitHub Traffic's rolling 14-day repository view count (not RAST instance telemetry), updated daily by GitHub Actions into the `repo-stats` branch.

See [docs/REPO-STATS.md](docs/REPO-STATS.md) for setup and exact definitions.

---

## Configuration & Build from Source

Default server paths (configured via `/etc/rast/rast.toml` or `RAST_*` environment variables — see [docs/CONFIGURATION.md](docs/CONFIGURATION.md) and `.env.example`):

| Item | Default Path |
| --- | --- |
| Configuration | `/etc/rast/rast.toml` |
| Database & backups | `/var/lib/rast/` |
| User files & shared folders | `/srv/rast/` |
| Binary | `/usr/local/bin/rast` |
| Systemd units | `rast.service`, `rast-worker.service` |

<details>
<summary>Build from source (Rust + Node.js 22+)</summary>

Node.js and npm are required **for the frontend build only** — the installed server never needs Node.js.

```bash
git clone --branch dev-rastplus https://github.com/latifangren/RAST.git rast
cd rast
npm --prefix frontend ci
npm --prefix frontend run build
cargo build --release --locked --bin rast
./target/release/rast version
```

</details>

---

## Documentation

| Topic | Guides |
| --- | --- |
| **Deployment** | [Installation](docs/INSTALL.md) · [Compatibility](docs/COMPATIBILITY.md) · [Configuration](docs/CONFIGURATION.md) · [Operations (backup, update, rollback)](docs/OPERATIONS.md) |
| **Administration** | [Users & Groups](docs/user-groups-handoff.md) · [Terminal](docs/TERMINAL.md) · [App Center](docs/package-center-handoff.md) · [Wallpapers & Licenses](docs/WALLPAPERS.md) |
| **Architecture & API** | [Architecture](docs/ARCHITECTURE.md) · [API Reference](docs/API.md) · [Realtime Sync Contract](docs/REALTIME.md) · [Repository Stats](docs/REPO-STATS.md) |
| **Security & Releases** | [Security Policy](SECURITY.md) · [Audit & Hardening Report](docs/audit-hardening-handoff.md) · [Changelog](CHANGELOG.md) |

---

## Support

RAST core is free and open source (MIT). If RAST saves you time on your server or homelab, you can support ongoing development via:

[![Saweria](https://img.shields.io/badge/Saweria-Lufria-faae2b?style=for-the-badge)](https://saweria.co/Lufria)
[![Buy Me a Coffee](https://img.shields.io/badge/Buy%20Me%20a%20Coffee-enrickoputw-FFDD00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=000000)](https://buymeacoffee.com/enrickoputw)

- **Indonesia (QRIS / GoPay / OVO / DANA / LinkAja):** [saweria.co/Lufria](https://saweria.co/Lufria)
- **International:** [buymeacoffee.com/enrickoputw](https://buymeacoffee.com/enrickoputw)

---

## License

MIT — see [LICENSE](LICENSE). Dependency licenses are listed in [docs/THIRD-PARTY-LICENSES.md](docs/THIRD-PARTY-LICENSES.md).
