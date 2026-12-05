# Rencana Implementasi End-to-End: RAST+ sebagai Pengganti CasaOS

Dokumen ini menjadi roadmap teknis untuk mengembangkan fork **`dev-rastplus`** agar mampu menggantikan CasaOS sepenuhnya:
1. Menghadirkan **Pasar Aplikasi Docker CasaOS** sebagai aplikasi/katalog **terpisah** yang berjalan berdampingan dengan **Package Center** bawaan RAST (tanpa memerlukan layanan CasaOS di masa depan).
2. Melengkapi fitur **NAS Storage** (Host Storage, Shares, Samba/SMB aman, kesehatan disk) agar setara atau lebih aman dari CasaOS.
3. Menyediakan jalur **migrasi aman, backup `/DATA`, rollback, dan cutover bertahap** untuk PC ini yang saat ini menjalankan CasaOS, Docker, RAST, dan Samba secara bersamaan.

> **Catatan Lingkungan Aktual (Hasil Inspeksi Langsung):**
> - Di PC ini **CasaOS** (`casaos.service`, `casaos-app-management`, `casaos-local-storage`, `casaos-gateway`, `casaos-message-bus`, `casaos-user-service`), **Docker** (`docker.service`), **RAST** (`rast.service`, `rast-terminal.service`), dan **Samba** (`smbd.service`, `nmbd.service`) **sedang aktif berjalan bersamaan** (berbeda dari catatan VM sebelumnya yang tidak memiliki CasaOS/Docker).
> - Katalog CasaOS di PC ini bersumber dari `/etc/casaos/app-management.conf` (3 feed `.zip`: `casaos.app/store/main.zip`, `big-bear-casaos`, dan `linuxserver.zip`) dengan cache lokal di `/var/lib/casaos/appstore/`.
> - Konfigurasi Samba CasaOS saat ini (`/etc/samba/smb.casa.conf`, di-include oleh `/etc/samba/smb.conf`) mengekspor path sangat luas (`/mnt`, `/home/ubuntu`, `/mnt/hdd2_HDD`, `/mnt/hdd2_HDD-1`, dll.) dengan `public = Yes`, `guest ok = Yes`, `read only = No`, dan `force user = root`. **Pola permisif ini berisiko tinggi dan TIDAK boleh ditiru ke dalam desain Samba RAST.**
> - Dokumen ini adalah rencana kerja. Jangan mematikan layanan CasaOS, mengubah konfigurasi Samba live, atau memodifikasi container berjalan sampai fase cutover yang sesuai disetujui.

---

## Arsitektur Target & Prinsip Pemisahan

```text
+-----------------------------------------------------------------------+
|                           RAST+ Desktop UI                            |
|                                                                       |
|  [Package Center] (Tetap Terpisah)   [CasaOS App Store] (Pasar ke-2)  |
|  - Runtime/App native RAST           - Sync feed .zip CasaOS          |
|  - Paket .rastpkg / GitHub           - Featured, Kategori, Sumber     |
|  - src/packages/*                    - Custom Install YAML            |
|  - frontend/src/apps/packages/*      - Launch & Open WebUI            |
|                                      - frontend/src/apps/casaos_store/|
+------------------+-----------------------------------+----------------+
                   |                                   |
                   v                                   v
      Native Package Engine              CasaOS Store & Compatibility Layer
      (tidak diubah perilakunya)         - Feed Parser + SQLite Catalog
                                         - Template Resolver ($AppID, dll.)
                                         - Scoped Compose Validator
                                         - Docker Worker (src/worker/*)
                                                       |
+------------------------------------------------------+----------------+
|                       NAS Storage & Host Layer                        |
|  - Host Storage & Disk/Mount Helper (rast-storage-helper.service)     |
|  - Host Files (Trash, Extract, Approved Roots)                        |
|  - RAST Shares + Least-Privilege Samba (smb.rast.conf)                |
|  - Backup Engine (/DATA scope + SHA-256 verification + Rollback)      |
+-----------------------------------------------------------------------+
```

### Prinsip Desain Wajib
1. **Dua Pasar Tetap Terpisah:** `Package Center` (`src/packages/`, `frontend/src/apps/packages/`) tidak dicampur dengan katalog Docker CasaOS. Keduanya punya entitas UI, tabel DB, dan lifecycle masing-masing.
2. **Default Path & Konvensi Mengikuti CasaOS (`/DATA/AppData/<app>`):** Untuk menjaga kompatibilitas migrasi penuh tanpa merusak bekas instalasi CasaOS, seluruh instalasi baru maupun hasil adopsi dari pasar CasaOS memakai `/DATA/AppData/<app_id>` sebagai default `$AppID` AppData dan mempertahankan struktur folder `/DATA` (`AppData`, `Documents`, `Downloads`, `Gallery`, `Media`), sambil tetap memberi opsi memilih path root storage `/mnt/...` bila admin menginginkannya saat install.
3. **Kompatibilitas Compose Terkurasi (Bukan Pelonggaran Global):** `src/docker/compose.rs` dan `src/worker/mod.rs` sengaja membatasi bind mount, `network_mode: host`, `privileged`, dan `devices`. Adaptasi untuk template CasaOS harus berupa **compatibility layer terpisah yang tervalidasi & teraudit**, bukan membuka validasi secara membabi buta.
4. **App Tidak Didukung Tetap Jelas:** Template yang membutuhkan fitur berisiko atau belum didukung (mis. `privileged: true`, capability kernel berbahaya, device pass-through tanpa allowlist, atau bind mount ke direktori sistem seperti `/etc`, `/usr`, `/var/run/docker.sock`) harus ditandai eksplisit sebagai **Unsupported / Requires Explicit Admin Override** di UI, bukan gagal diam-diam.
5. **Samba Aman secara Default:** Share SMB baru di RAST wajib memakai autentikasi user, ACL jelas, dan path terbatas ke root/share yang diizinkan (tanpa `guest ok = Yes` + `force user = root` ke `/mnt` atau `/home/*`).
6. **Gate Penghapusan CasaOS Tetap Aktif:** `POST /api/admin/storage/casaos/remove` tetap diblokir (`409` / `503`) sampai backup `/DATA` terverifikasi dan skenario rollback selesai diuji.

---

## Ringkasan Fase

| Fase | Fokus Utama | Ketergantungan |
| --- | --- | --- |
| **Phase 0** | Baseline workspace, build frontend/backend, audit live host (read-only) | `dev-rastplus` (`e549635`) |
| **Phase 1** | CasaOS Catalog Sync, Multi-Repo Feed, & Metadata Parser (`x-casaos`) | Phase 0 |
| **Phase 2** | Template Resolver & Safe Compose Compatibility Layer | Phase 1 |
| **Phase 3** | UI CasaOS App Store (Pasar ke-2) & Full Docker App Lifecycle | Phase 1, Phase 2 |
| **Phase 4** | Kelengkapan NAS Storage & Manajemen Samba (SMB) Aman | Phase 0 (`dev-rastplus` Tahap 0–4) |
| **Phase 5** | Adopsi & Migrasi Live Container/Mount CasaOS di PC Ini | Phase 3, Phase 4 |
| **Phase 6** | Backup Scope `/DATA`, Verifikasi Integritas, & Mekanisme Rollback | Phase 4, Phase 5 |
| **Phase 7** | Staged Cutover, Pelepasan CasaOS (`remove`), & Kesiapan Rilis Fork | Phase 5, Phase 6 |

---

## Phase 0 — Baseline Workspace, Toolchain & Audit Live Host

**Tujuan:** Memastikan seluruh toolchain backend dan frontend siap di branch `dev-rastplus`, serta memetakan inventaris aktual CasaOS di PC ini secara read-only sebelum perubahan kode dimulai.

### Checklist Implementasi
- [ ] Pastikan working directory berada di branch `dev-rastplus` dan sinkron dengan `origin/dev-rastplus`.
- [ ] Pasang dependensi frontend (`npm --prefix frontend ci`) dan verifikasi `npm --prefix frontend run build` / typecheck berjalan bersih.
- [ ] Verifikasi baseline backend: `cargo test --lib` (673 passed) dan cek kompilasi `cargo check --tests`.
- [ ] Buat snapshot dokumentasi read-only kondisi live host saat ini (tanpa mengubah file sistem):
  - Daftar container Docker aktif, port terpakai, dan bind mount di `/DATA/AppData`.
  - Daftar mount di `/proc/self/mountinfo` dan share di `/etc/samba/smb.casa.conf`.
  - Daftar feed store di `/etc/casaos/app-management.conf` sebagai data uji parser.
- [ ] Tetapkan batas izin & path kerja: pisahkan folder kerja RAST baru (mis. `<data_dir>/casaos-store/` untuk cache katalog, dan opsi root app data saat install).

### Kriteria Penerimaan (Acceptance Criteria)
- [ ] Backend (`cargo check --all-targets`) dan frontend (`npm --prefix frontend run build`) sukses tanpa error.
- [ ] Tidak ada perubahan apa pun pada layanan live (`casaos*`, `smbd`, `docker`, `rast`) selama Phase 0.

---

## Phase 1 — CasaOS Catalog Sync, Multi-Repo Feed & Metadata Parser

**Tujuan:** Membangun mesin sinkronisasi katalog Docker CasaOS di backend RAST sehingga RAST mampu mengunduh, memvalidasi, mengindeks, dan memperbarui katalog aplikasi dari banyak repositori `.zip` format CasaOS tanpa bergantung pada `casaos-app-management.service`.

**Dependensi:** Phase 0.

### Checklist Implementasi
- [ ] **Skema Database (`migrations/0039_casaos_store.sql`):**
  - Tabel `casa_store_sources`: `id`, `name`, `url`, `kind` (`official`/`community`/`custom`), `enabled`, `last_synced_at`, `last_error`, `app_count`, `etag`/`sha256`.
  - Tabel `casa_store_apps`: `id`, `source_id`, `app_id` (slug/folder name), `title`, `tagline`, `description`, `category`, `developer`, `author`, `icon_url`, `thumbnail_url`, `screenshots_json`, `architectures_json`, `main_service`, `port_map`, `scheme`, `index_path`, `tips_json`, `compose_yaml`, `raw_metadata_json`, `featured`, `updated_at`.
  - Tabel `casa_store_categories`: daftar kategori hasil sinkronisasi (`category-list.json`) + jumlah app.
  - Seed default source (dapat diaktifkan/nonaktifkan admin): official `https://casaos.app/store/main.zip`, serta dukungan menambah repo komunitas (mis. BigBearCasaOS, LinuxServer) lewat UI/API.
- [ ] **Safe Archive Downloader & Parser (`src/casaos_store/`):**
  - Unduh `.zip` lewat HTTP client aman dengan batas ukuran maksimum, timeout, validasi URL (tolak SSRF/file://, hanya HTTPS/HTTP terkonfigurasi), dan cek ETag/SHA-256.
  - Ekstrak atau baca entry `.zip` secara in-memory / staging terisolasi dengan proteksi zip-slip, batas jumlah file, dan tanpa mengikuti symlink.
  - Parse struktur repo CasaOS:
    - `category-list.json`
    - `recommend-list.json` (untuk *Featured Apps*)
    - `Apps/<AppName>/docker-compose.yml` (ambil service YAML + root `x-casaos` + per-service `x-casaos` untuk deskripsi port/env/volume).
  - Dukungan multi-bahasa fallback (`en_us` → key pertama yang tersedia) untuk `title`, `tagline`, `description`, `tips`.
  - Normalisasi kategori & filter arsitektur host (`amd64`/`arm64`) agar app yang tidak cocok arsitekturnya ditandai jelas.
- [ ] **API Backend (`src/api/casaos_store.rs`, admin-only):**
  - `GET /api/admin/casa-store/sources` — daftar repo katalog & status sync.
  - `POST /api/admin/casa-store/sources` — tambah custom repo URL `.zip`.
  - `DELETE /api/admin/casa-store/sources/{id}` & `PATCH /api/admin/casa-store/sources/{id}` (enable/disable).
  - `POST /api/admin/casa-store/sync` — trigger sinkronisasi (async job + event progress).
  - `GET /api/admin/casa-store/apps` — query dengan parameter `q`, `category`, `sourceId`, `featured`, `installedOnly`, pagination.
  - `GET /api/admin/casa-store/apps/{id}` — detail app + schema konfigurasi (ports, envs, volumes, tips, status kompatibilitas).
- [ ] **Audit & Event:** Catat setiap penambahan/penghapusan repo dan sinkronisasi di `audit_logs`.

### Kriteria Penerimaan (Acceptance Criteria)
- [ ] RAST dapat mem-parse contoh `.zip` dari official CasaOS store dan BigBearCasaOS secara offline (unit test dengan fixture `.zip`).
- [ ] Duplikasi app lintas repo (mis. `2FAuth` atau `AdGuard Home` dari repo berbeda) tetap bisa dibedakan berdasarkan `source_id` dan `app_id`.
- [ ] `Package Center` (`src/packages/`) tetap tidak tersentuh dan tidak menampilkan entri dari `casa_store_apps`.

---

## Phase 2 — Template Resolver & Safe Compose Compatibility Layer

**Tujuan:** Mengubah template `docker-compose.yml` bergaya CasaOS menjadi Compose project yang aman dijalankan oleh Docker worker RAST, sekaligus menangani variabel, bind mount, network mode, dan kasus tidak didukung secara eksplisit.

**Dependensi:** Phase 1.

### Checklist Implementasi
- [ ] **Template Extractor & Pre-Install Schema (`src/casaos_store/template.rs`):**
  - Ekstrak semua variable placeholder CasaOS umum: `$AppID`, `$PUID`, `$PGID`, `$TZ`, `$DATA` (atau path root app data terpilih), serta env dari Compose + deskripsi `x-casaos`.
  - Bangun struktur form konfigurasi otomatis untuk UI: daftar port (`host:container/proto`), daftar volume (`host_source -> container_target`, `ro/rw`), daftar env (deteksi key sensitif seperti `PASSWORD`, `TOKEN`, `SECRET`, `KEY` agar otomatis bertipe `secret: true` dan terenkripsi di `apps.env_json`), dan opsi restart policy.
- [ ] **Compatibility Classifier (Pre-flight Check):**
  - Klasifikasikan setiap app katalog menjadi:
    1. `supported`: langsung kompatibel dengan sandbox Compose RAST standar atau scoped host root.
    2. `requires_override`: menggunakan `network_mode: host`, `devices` tertentu (mis. `/dev/dri` untuk transcoding), atau capability tambahan (`NET_ADMIN`, `NET_RAW` untuk VPN/AdGuard/Pi-hole).
    3. `unsupported`: memakai `privileged: true`, mount `/var/run/docker.sock` tanpa mode read-only khusus/izin admin, mount direktori sistem terlarang (`/etc`, `/boot`, `/usr`, `/bin`, `/sbin`), atau `build:` lokal yang belum didukung.
- [ ] **Perluasan Validator Compose yang Terkurasi (`src/docker/compose.rs` & `src/worker/mod.rs`):**
  - Pertahankan validator ketat default untuk app Compose biasa (`/api/apps` standar).
  - Tambahkan mode/kebijakan eksplisit **CasaOS/Admin-Approved Profile** pada `validate_normalized_config` (tidak blanket relaxation!):
    - **Bind Mounts:** Izinkan mount ke `<app_dir>/data` **PLUS** direktori di dalam root yang disetujui RAST (`host_roots` non-system atau base path app data yang dikonfigurasi admin seperti `/DATA/AppData/<slug>` atau `/mnt/<volume>/AppData/<slug>`), tetap menolak symlink traversal dan direktori sistem terlarang.
    - **Network Mode:** Izinkan `network_mode: host` hanya jika profil app mengaktifkan flag `allow_host_network` (dicatat di audit & dikonfirmasi admin saat install).
    - **Capabilities & Devices:** Allowlist sempit yang bisa di-opt-in per app (mis. `NET_ADMIN` / `NET_BIND_SERVICE` atau `/dev/dri`) dengan konfirmasi eksplisit; tetap tolak `SYS_ADMIN`, `SYS_MODULE`, dan `privileged: true` secara default (atau kunci di balik status *Unsupported* kecuali memang ada kebijakan override terpisah di masa depan).
- [ ] **Port Conflict Detector:**
  - Cek port host yang diminta terhadap port milik RAST sendiri, container Docker lain yang berjalan, dan `apps` yang sudah terdaftar di RAST sebelum deploy dimulai.
- [ ] **Default AppData Path Mengikuti CasaOS (`/DATA/AppData/<app_id>`):**
  - Tetapkan `/DATA/AppData/<app_id>` sebagai default `$AppID` AppData dan `/DATA` (`Documents`, `Downloads`, `Gallery`, `Media`) sebagai default host-data root yang disetujui untuk pasar CasaOS, sehingga migrasi maupun reinstall tidak memecah path bekas instalasi CasaOS.
  - Tetap sediakan opsi override path di form install (mis. mengarahkan ke `/mnt/<volume>/AppData/<app_id>`) bagi admin yang ingin memakai disk tambahan, serta pertahankan penamaan container/Compose project yang kompatibel saat adopsi.

### Kriteria Penerimaan (Acceptance Criteria)
- [ ] Unit test memverifikasi substitusi `$AppID`/`$PUID`/`$PGID`/`$TZ` menghasilkan path bersih tanpa `..` atau injeksi karakter shell.
- [ ] Template berbahaya (mount `/etc`, `privileged: true`, `docker.sock` tanpa izin) ditolak dengan alasan terstruktur yang terbaca di UI.
- [ ] Template standar CasaOS (seperti `Alist`, `Audiobookshelf`, `Karakeep`) lolos validasi ke direktori app data yang disetujui; app dengan `network_mode: host` (seperti `AdGuard Home (HOST)`) terdeteksi sebagai `requires_override` dan hanya lolos setelah opt-in admin.

---

## Phase 3 — UI Pasar CasaOS App Store & Full Docker App Lifecycle

**Tujuan:** Membangun UI **CasaOS App Store** sebagai aplikasi desktop terpisah di RAST (mengikuti pola visual katalog pada referensi screenshot Anda) lengkap dengan proses install, update, uninstall, logs, dan buka WebUI.

**Dependensi:** Phase 1, Phase 2.

### Checklist Implementasi
- [ ] **Aplikasi Desktop Terpisah (`frontend/src/apps/casaos_store/` & `frontend/src/apps/registry.ts`):**
  - Daftarkan ikon/app khusus (mis. `casaos-store` — "Docker App Store" / "CasaOS Store", admin-only) terpisah dari `packagesApp` ("Package Center") dan terpisah dari `applicationsApp` ("Applications" raw Compose).
  - Bangun komponen UI:
    - **Featured Apps Carousel:** banner/thumbnail + ikon + tagline + tombol `Install` / `Open`.
    - **Toolbar Filter:** dropdown Kategori (`All`, `Media`, `Cloud`, `Networking`, `AI`, dll.), dropdown Sumber Repo (`All`, `Official`, `BigBearCasaOS`, dll.), kolom pencarian, penghitung jumlah app, dan tombol **Manage Sources** + **Sync Catalog**.
    - **Tombol `Custom Install`:** modal import/paste `docker-compose.yml` (mendukung format Compose standar maupun `x-casaos`) + preview validasi sebelum deploy.
    - **Grid Kartu App:** ikon, nama, deskripsi singkat 2 baris, badge kategori, status compatibility (`Supported`, `Needs Review`, `Unsupported`), dan tombol aksi kontekstual (`Install`, `Launch & Open`, `Manage`).
- [ ] **Modal Detail & Konfigurasi Install:**
  - Tampilkan screenshots, `tips.before_install`, sumber repo, dan badge status kompatibilitas.
  - Form interaktif untuk ubah Port Host, Path Volume (dengan pemilih direktori dari Host Roots/Storage RAST), dan Environment Variables (input password ter-masking).
  - Jika status `requires_override`: tampilkan kotak peringatan risiko jelas + checkbox persetujuan admin sebelum tombol Install aktif.
- [ ] **Backend Lifecycle & Penyimpanan (`migrations/0040_casaos_installed_apps.sql` + `src/api/casaos_store.rs`):**
  - Hubungkan instalasi ke tabel `apps` + metadata tambahan `casa_app_instances` (`app_id` FK ke `apps.id`, `source_id`, `catalog_app_id`, `version_tag`, `webui_scheme`, `webui_port`, `webui_path`, `icon_url`, `override_flags_json`, `appdata_dir`).
  - Endpoint aksi penuh:
    - `POST /api/admin/casa-store/apps/{id}/install` (membuat direktori app data, menulis Compose + `.env`, menjalankan deploy async via Docker worker + progres pull image).
    - `POST /api/admin/casa-store/custom-install`
    - `POST /api/admin/casa-store/instances/{id}/start|stop|restart|update` (pull image terbaru + redeploy Compose dengan konfigurasi tersimpan).
    - `DELETE /api/admin/casa-store/instances/{id}` (hapus container/project + opsi eksplisit hapus atau pertahankan folder AppData).
  - **WebUI Launcher (`Launch & Open`):** resolve URL dari `scheme` + host aktif + `webui_port` + `index_path` (dan siapkan opsi reverse-proxy / tab baru yang aman).
  - **Real-time Progress:** stream status pull/deploy via `state.events` sehingga bar progres di UI ter-update langsung tanpa refresh manual.
- [ ] **Shortcut Desktop / Launcher:** Opsional tampilkan shortcut app Docker yang terpasang di Launcher/Desktop RAST dengan ikon dari katalog sehingga pengalaman pengguna terasa *seamless* seperti CasaOS.

### Kriteria Penerimaan (Acceptance Criteria)
- [ ] Admin dapat menambah repo `.zip`, sync katalog, mencari app, mengubah port/volume di modal install, men-deploy container, melihat log, dan membuka WebUI lewat `Launch & Open`.
- [ ] Non-admin tidak bisa melihat atau memanggil endpoint pasar CasaOS (`403`).
- [ ] `Package Center` bawaan RAST tetap berjalan terpisah tanpa tabrakan ID, slug, atau tabel DB.

---

## Phase 4 — Kelengkapan NAS Storage & Manajemen Samba (SMB) Aman

**Tujuan:** Melengkapi fitur Host Storage & Shares yang sudah ada di `dev-rastplus` (Tahap 0–4 + `share_locations`) dengan manajemen **Samba (SMB)** di RAST, monitoring kesehatan disk, dan penanganan drive eksternal/USB agar RAST menggantikan seluruh fungsi NAS CasaOS.

**Dependensi:** Phase 0 (dibangun di atas `src/host_storage/` dan `migrations/0037_share_locations.sql`).

### Checklist Implementasi
- [ ] **Desain Samba Aman di RAST (`migrations/0041_smb_shares.sql` + `src/host_storage/smb.rs`):**
  - **Aturan Keamanan Wajib:**
    - Jangan pernah mempublikasikan root filesystem, `/mnt` mentah, atau `/home/ubuntu` sebagai guest-writable `force user = root` (menghindari pola `/etc/samba/smb.casa.conf`).
    - Setiap SMB share wajib mengikat ke `share` RAST (atau `share_location` / `host_root` yang valid & non-system) dengan mode eksplisit (`read-only` default atau `read-write` terbatas), daftar user/grup yang diizinkan (`valid users`), serta opsi `guest_ok` **mati secara default** (jika pun diaktifkan admin, hanya untuk share publik tertentu dan tidak pernah `force user = root`).
  - **Manajemen Akun SMB:**
    - Sinkronisasi/set password Samba terpisah (`smbpasswd` melalui privileged helper) untuk user RAST yang diberi akses SMB (atau mapping user Linux non-root khusus / `rast-smb` dengan ACL filesystem terkontrol).
  - **Privileged Helper (`rast-storage-helper.service`):**
    - Tambah operasi bertipe baru di `src/host_storage/protocol.rs` & `daemon.rs`: tulis atomik ke file konfigurasi terisolasi `/etc/samba/smb.rast.conf`, jalankan `testparm -s` untuk validasi sintaks sebelum aktivasi, dan reload `smbd` secara aman.
    - Pastikan `/etc/samba/smb.conf` memiliki satu baris `include = /etc/samba/smb.rast.conf` (di tahap migrasi/aktivasi, belum menimpa `smb.casa.conf` sebelum cutover).
- [ ] **UI Control Panel → Shares (`frontend/src/apps/controlpanel/shares.ts`):**
  - Tambahkan bagian **Network Sharing (SMB)** pada setiap share: toggle aktifkan SMB, status read-only/read-write, daftar user yang diizinkan, serta alamat koneksi siap salin (`\\<host-ip>\<share-name>` dan `smb://<host-ip>/<share-name>`).
  - Tampilkan indikator status `smbd.service` dan tombol tes validasi konfigurasi.
- [ ] **Peningkatan Storage Manager (`frontend/src/apps/storage/index.ts` & `src/host_storage/`):**
  - **Disk Health / SMART Ringkas:** baca status kesehatan dasar (`smartctl -H` jika tersedia via helper read-only atau atribut sysfs) & suhu disk di Storage Manager.
  - **USB / Removable Drive Handling:** deteksi perangkat `removable: true` di inventory agar mudah di-mount/unmount satu klik ke `/mnt/<label>` (tetap lewat job journal `storage_operations` & opsi default read-only/aman) serta aman saat eject (*unmount + sync*).
  - **Host Files & Trash Polish:** verifikasi UI Host Files untuk operasi copy/move/extract/trash/restore pada volume besar berjalan lancar.

### Kriteria Penerimaan (Acceptance Criteria)
- [ ] Admin bisa membuat share folder di `/mnt/<volume>/<folder>`, mengaktifkan SMB dengan akses user tertentu, memvalidasi hasil `testparm -s`, dan mengakses share tersebut dari klien SMB (Linux/Windows/macOS) tanpa login guest root.
- [ ] Invalid config SMB selalu gagal di `testparm` dan tidak pernah me-reload `smbd` dengan konfigurasi rusak.
- [ ] Smoke test baru untuk SMB config generation & path restriction lolos.

---

## Phase 5 — Adopsi & Migrasi Live Container, Mount & Share dari CasaOS

**Tujuan:** Menguji dan menyempurnakan alur migrasi di PC nyata ini agar container Docker CasaOS yang sudah jalan (beserta `/DATA/AppData/*`, mount `/mnt/*`, dan share SMB) dapat diambil alih oleh RAST secara bertahap tanpa kehilangan data.

**Dependensi:** Phase 3, Phase 4.

### Checklist Implementasi
- [x] **Inspeksi implementasi tahap 5 dan unit test (`src/host_storage/casaos.rs`, `e549635`):** mount adoption non-`/DATA`, import metadata app, autostart handover, dan `removal_gates` bersifat eksplisit dan non-destruktif; validasi terhadap layanan host live masih terbuka.
- [x] **Deployment fork ke `rast.service` (5 Desember 2026):** Biner fork release (`78bdb5b`, SHA-256 `f6564494a86f72c8db42b77bef9349a276a9e0d7a85ccb9e3c46d6db369a689d`) berhasil dipasang di `/usr/local/bin/rast`. Service `active/running` (PID 2259205), listener `192.168.100.40:8720`, `/healthz` ok, migrasi DB 31 → 41 sukses, akun admin terpreservasi, biner asli ter-backup di `/usr/local/bin/rast.v0.11.0-orig`. Perbandingan pascadeploy mengonfirmasi layanan host lain, container, mountinfo, dan konfigurasi tidak berubah. Login akun lama dikonfirmasi pengguna pada 02:42 WIB; tes login API yang diotorisasi pengguna pada 02:53 WIB berhasil (HTTP 200, cookie sesi hanya di memori), menutup verifikasi deploy terakhir. Interupsi tool `run_officejs is not available here` pada pemeriksaan awal tetap dicatat sebagai riwayat, bukan kegagalan deploy. [Bukti deployment](RAST-CASAOS-PHASE5-STAGING.md#deployment-fork-live-ke-rastservice--5-desember-2026).
  - [x] Checkout/pull `dev-rastplus` ke `4905e5555a39ae7ca854a8839597e4c222dab9ca` (HEAD commit docs `78bdb5b`).
  - [x] Backup biner asli ke `/usr/local/bin/rast.v0.11.0-orig`; hash identik dan cocok dengan executable layanan live (`bf7a96762aeee9ab273469863b77cb04d7e0312a75f7de697694fda67c21d5c4`).
  - [x] Konfirmasi user atas cakupan database (DB bisa ditimpa, hanya berisi akun login).
  - [x] Build release serial (`-j 1`, VM mati), verifikasi checksum biner, atomic swap ke `/usr/local/bin/rast`, restart `rast.service`, migrasi DB 31 → 41, `/healthz` ok, aset UI terverifikasi, dan audit non-interferensi host pass.
- [ ] **Persiapan sebelum validasi host:** inventaris snapshot (container aktif, Compose project, env, mount, share SMB) dan backup `/DATA/AppData` serta Compose files secara read-only.
- [x] **Validasi live read-only (5 Desember 2026, PASS terbatas):** login API dan `GET /api/admin/storage/casaos` berhasil; seluruh 72 mount namespace RAST dan 20 direktori AppData (nama, entries, flag native) cocok dengan ground truth. `/DATA` adalah direktori pada `/dev/sda2`, bukan mount tersendiri. Inventaris host: 12 container (7 running), label Compose, dan 6 share SMB terkonfigurasi (0 koneksi saat observasi). Tidak ada perubahan layanan, mount, konfigurasi, atau lifecycle container. [Bukti, perbandingan, dan batas](RAST-CASAOS-PHASE5-STAGING.md#validasi-live-read-only--5-desember-2026).
  - [x] Perbedaan namespace terdokumentasi: mountinfo shell 56 entri vs proses RAST 72; entri tambahan berasal dari sandbox systemd, bukan adopsi disk.
  - [x] `imports=[]` dan `adoptedMounts=[]` cocok dengan 0 row metadata; tidak ada mismatch pada field yang dapat dibandingkan.
  - [ ] **Batas native:** jalur helper native terverifikasi live pada retry #7 (`prowlarr`, `gopeed`, `multica` **3/9 HTTP 200**), sedangkan **6/9 app native** (`9router-go`, `alist`, `anaconda3`, `big-bear-dockhand`, `blinko`, `obsidian`) mengembalikan **HTTP 400** pada `prepare_adoption`/reader safety sesuai hasil scan `95c47cc` (bukan error helper/503). [Hasil retry #7](RAST-CASAOS-PHASE5-STAGING.md#retry-helper-7-h1-h6-pass-dengan-gate-h5-prowlarr-5-desember-2026-2138-2140-wib).
  - [ ] **Batas Docker & portConflicts pasca-retry #7:** `dockerAvailable=true` dan `dockerReason="docker worker is reachable"` terkonfirmasi pasca-reboot (`rast-worker.service` PID **8206** aktif manual, masih `disabled` saat boot). `portConflicts=[]` belum membuktikan bebas konflik untuk 6 app native yang tertolak mapping-nya (`400`), maupun 11 app tanpa `/var/lib/casaos/apps/<app>/docker-compose.yml`.
- [x] **Aktivasi integrasi Docker live — retry #3 PASS (5 Desember 2026, 06:10–06:11 WIB):** pengguna mengizinkan retry meski ada riwayat crash CasaOS, dengan baseline 10 container/7 running dan instalasi worker existing. Langkah 1–7 PASS; laporan awal/akhir `dockerAvailable=true` DAN `dockerReason="docker worker is reachable"`, body lengkap dan 465 nilai field disimpan root-only. Observasi pasca-gate **70.565 detik**; PID/StartedAt/RestartCount semua container tetap identik. CasaOS tidak teramati crash/restart dalam jendela ini: PID **2367609**, `NRestarts=22` sebelum/sesudah, journal crash/restart baru kosong. Ini tidak membuktikan bug heap sudah diperbaiki. Status akhir `docker_enabled=true`, RAST PID **2420891**, worker PID **2420789** active tetapi tetap **disabled saat boot**; reboot belum diuji. Tidak ada rollback yang diperlukan. [Bukti retry #3 dan batas hasil](RAST-CASAOS-PHASE5-STAGING.md#retry-docker-3-atas-izin-pengguna--5-desember-2026).
  - [x] **Percobaan pertama, 03:55:** baseline, akun `rast-worker` (UID 994, grup primer `rast`/GID 986, tambahan `docker`), unit/drop-in UID peer 996, socket 0660, checksum executable, handshake positif/negatif, dan aktivasi sementara Langkah 1–6 lolos. User web tetap tanpa grup Docker. [Pelaksanaan dan rollback pertama](RAST-CASAOS-PHASE5-STAGING.md#percobaan-integrasi-docker-live-dan-rollback--5-desember-2026).
  - [x] **Rollback pertama, 03:55:** seluruh 12 container saat itu beserta StartedAt/RestartCount/ports/mounts tidak berubah, 7 tetap running, layanan selain RAST/mountinfo/image inventory/config hashes/nama AppData identik baseline.
  - [x] **Gate retry disetujui pengguna, 04:18:** wajib `dockerAvailable=true` DAN `dockerReason="docker worker is reachable"`; nilai lain tetap gagal. Pengambilan body lengkap dan field nonrahasia sebelum evaluasi serta observasi 70 detik tetap wajib jika baseline lolos. Tidak ada syarat lain yang dilonggarkan.
  - [x] **Rekonsiliasi penghapusan, 04:57:** pengguna mengonfirmasi bahwa container stopped `9router-go`/`obsidian` beserta image dihapus sendiri pada 04:19, lalu menyetujui baseline 10 container/7 running. Penghapusan tersebut bukan lagi anomali yang belum diakui; seluruh metadata sepuluh container dan image cocok dengan snapshot pascapenghapusan.
  - [x] **Diagnosis restart CasaOS & putusan penahanan retry (05:45):** `casaos.service` keluar dengan exit status `2/INVALIDARGUMENT` pada 04:47:55 akibat `fatal error: found pointer to free object` pada garbage collection sweeping. Analisis 3 boot membuktikan 44 exit fatal serupa (34 pointer to free object, 9 bad pointer in Go heap). Pola ini independen dari penghapusan aplikasi jam 04:19 dan berkorelasi dengan bug upstream `IceWhaleTech/CasaOS#2581` / PR `#2582` (unsafe.Pointer recast gopsutil). Putusan: tahan retry Docker RAST sampai ada penanganan terkontrol terhadap ketidakstabilan CasaOS.
- [x] **Setup storage helper live: retry #7 H1-H6 PASS (21:38-21:40 WIB).** Baseline fresh pasca-reboot (`~21:09 WIB`): CasaOS patched PID **1331**/`NRestarts=0`, RAST PID **1373**/`NRestarts=0`, worker PID **8206**/`NRestarts=0` (handshake `op=version` ok, tetap `disabled` saat boot), 10 container/7 running, `0` koneksi established ke `:8720`. H2 prasyarat lolos; H3 `storage enable` memasang dan mengaktifkan `rast-storage-helper.service` root PID **32723** (`enabled` saat boot, `/run/rast-storage` `0750`, socket `0660 root:rast`); H4 handshake `storage status` sukses sebagai `root` dan `rast` (v0.11.0) serta menolak `nobody`. H5 login fresh HTTP 200 + cek `GET /api/admin/storage/casaos` (`dockerAvailable=true`, `dockerReason="docker worker is reachable"`); gate utama `GET /api/admin/storage/casaos/apps/prowlarr` **HTTP 200** tanpa `mappingError` (1 service/1 volume/1 port); ekspansi baca ke 9 app native memberi **3/9 HTTP 200** (`prowlarr`, `gopeed`, `multica`) dan **6/9 HTTP 400** yang diprediksi (`9router-go`, `alist`, `anaconda3`, `big-bear-dockhand`, `blinko`, `obsidian`), nol error 500/503. H6 **28/28 PASS**; seluruh hash, mountinfo (`74` entri), container uptime, tabel storage kosong, dan CasaOS (0 fatal error pada 29 entri journal) tetap utuh. Helper tetap terpasang dan aktif; rollback tidak diperlukan. [Bukti retry #7](RAST-CASAOS-PHASE5-STAGING.md#retry-helper-7-h1-h6-pass-dengan-gate-h5-prowlarr-5-desember-2026-2138-2140-wib).
- [ ] **Uji adopsi aman yang disetujui:** validasi positif mount non-`/DATA`; uji impor metadata app tanpa lifecycle handover; catat bukti dan cara membatalkan setiap langkah.
  - [x] **Gate staging terbatas (4 Desember 2026):** mount sintetis `/DATA/phase5-mount-proof` tetap ber-owner `rast` dan mempertahankan row `managed_mounts` setelah restart RAST serta reboot VM dengan fixture boot guest. Detach metadata-only melalui API mengembalikan owner default `casaos`, tanpa perubahan mount/data/container; row tidak muncul kembali setelah restart dan reboot. Bukti dan cara membatalkan tercatat di [hasil restart/detach staging](RAST-CASAOS-PHASE5-STAGING.md#hasil-restart-dan-detach-mount--4-desember-2026). Ini bukan bukti remount otomatis RAST, mount ber-provenance CasaOS nyata, atau validasi host live; checklist induk tetap terbuka.
  - [ ] **Uji adopsi metadata-only `prowlarr` (5 Desember 2026, 21:59 WIB — berhenti terkontrol di Step 2):** Step 1 (baseline fresh, inventaris 10 container/6 share SMB/74 mountinfo, dan backup tar.gz `/DATA/AppData/prowlarr` + `/var/lib/casaos/apps/prowlarr`) PASS. Step 2 (`GET /api/admin/casa-store/adopt/prowlarr/plan`) mengembalikan **HTTP 409 Conflict** (`"Docker has no matching non-one-off container for every Compose service"`) karena `prowlarr` tidak memiliki container Docker pada host. Sesuai aturan stop, `POST` adopsi tidak dijalankan (fallback `host_storage` tidak dipakai karena rute `casa-store` tersedia); seluruh DB (`0` row), container, layanan, dan file host tetap utuh. [Bukti dan panduan undo](RAST-CASAOS-PHASE5-STAGING.md#uji-adopsi-aman-prowlarr-metadata-only--berhenti-terkontrol-pada-step-2-5-desember-2026-2159-wib).
- [ ] **Verifikasi autostart dan SMB:** hanya setelah rencana perubahan spesifik dan window pemeliharaan disetujui; jangan ubah Samba/CasaOS live tanpa otorisasi.
- [ ] **Guardrails Migrasi Wajib (Pre-Adoption Safeguards):**
  - **Inventory & Backup Dulu:** Buat snapshot inventaris (container aktif, Compose project, env, mount, share SMB) serta backup `/DATA/AppData` & Compose files sebelum perubahan apa pun dijalankan.
  - **Preview Diff Sebelum Eksekusi:** Tampilkan pratinjau perubahan Compose/volume/port/mount ke admin sebelum konfirmasi adopsi.
  - **Non-Destructive & Idempotent:** Jangan pernah menimpa file Compose asli, direktori `/DATA/AppData/<app>`, atau container berjalan secara diam-diam; menjalankan ulang proses adopsi untuk app yang sudah diadopsi harus bersifat idempotent (aman diulang tanpa merusak data).
  - **Rollback per Langkah:** Setiap app/mount/share yang diadopsi menyimpan state asal sehingga bisa dikembalikan ke kendali CasaOS bila terjadi masalah selama masa koeksistensi.
- [ ] **Verifikasi Live Tahap 5 yang Sudah Ada (`dev-rastplus` `e549635`):**
  - Belum dijalankan pada host live: audit endpoint `GET /api/admin/storage/casaos` terhadap `/DATA` dan container yang sedang jalan.
  - Belum diuji positif: `POST /api/admin/storage/casaos/mounts/adopt` pada mount non-`/DATA` yang aman.
- [ ] **App CasaOS: Adopsi Metadata Saja Saat Koeksistensi (`src/host_storage/casaos.rs` & `src/api/host_storage.rs`):**
  - Endpoint eksplisit `POST /api/admin/storage/casaos/apps/{app}/adopt` mencatat mapping impor dan audit tanpa mengambil alih lifecycle container; UI menjelaskan CasaOS tetap mengelola container.
  - Alur ini tidak mengonversi app menjadi managed RAST app dan tidak boleh dianggap handover lifecycle. Adopsi managed tetap menunggu backup dan prosedur rollback yang teruji.
  - Sediakan alur **Adopt into RAST Store** untuk app CasaOS yang ditemukan di `/DATA/AppData/<app>`:
    - Pertahankan nama Compose project, nama container, volume mapping, dan direktori `/DATA/AppData/<app>` agar container eksisting tetap utuh tanpa *break* data atau link antar-container.
    - Baca Compose asli dan `.env` opsional dari `/DATA/AppData/<app>` bila tersedia, atau dari lokasi bawaan `/var/lib/casaos/apps/<app>` melalui storage helper Linux tanpa mengubah izin file. Nilai environment yang diimpor disimpan terenkripsi di `apps.env_json` dan tidak dikirim ke UI. Adopsi awal tidak membaca environment dari container aktif.
    - Cocokkan dengan entri katalog di `casa_store_apps` (jika ada) untuk mendapatkan ikon, kategori, dan konfigurasi WebUI `Launch & Open`.
    - Buat record di `apps` + `casa_app_instances` menggunakan project Compose yang sama. Registrasi ini tidak memindahkan kontrol lifecycle; handover merupakan langkah terpisah setelah validasi dan rollback teruji.
  - **Implementasi Adopt into RAST Store (uji API satu app dummy di VM lulus; belum dideploy ke host aktif):** endpoint admin `GET /api/admin/casa-store/adopt/{app}/plan` dan `POST /api/admin/casa-store/adopt/{app}`, serta tombol `Adopt to Store`. POST wajib konfirmasi, memakai validasi worker, menyimpan `apps` + `casa_app_instances.adopted_from_casaos = 1`, dan tidak mengantrekan `compose up/down/restart`. Template tersimpan hanya berisi referensi environment; semua nilai environment hasil impor ditandai secret untuk enkripsi.
  - **Batas implementasi awal:** wajib `name:` project literal yang valid; tidak menebak project dari nama folder atau environment container aktif. `.env` memakai subset literal konservatif, `env_file` hanya `.env`; interpolasi kompleks/host environment yang tidak tersedia ditolak. Relative bind mount lokal di-resolve terhadap direktori asal dengan mount flags tetap dipertahankan; parent traversal/symlink file dan direktori app ditolak. Judul, ikon, dan kategori memakai katalog jika tersedia, lalu fallback ke metadata instalasi `x-casaos`. WebUI memakai skema/path instalasi jika tersedia; port memakai metadata instalasi yang cocok dengan port publik, atau port publik dari Compose, bukan default katalog. Untuk app tanpa port publik, port literal `x-casaos` tetap dapat digunakan (misalnya mode host network). Update template app adopsi sementara ditolak agar tidak melewati renderer instalasi baru yang dapat mengubah identitas/mount/environment.
  - **Pemeriksaan identitas sebelum registrasi:** preview dan POST mencocokkan label Docker untuk project, service, working directory, dan satu berkas Compose sumber yang sama. Perlu ada container non-one-off untuk setiap service; container boleh berhenti. Jika label hilang, sumber berbeda, project terdiri dari beberapa berkas, atau worker tidak bisa mengonfirmasi, adopsi ditolak. Pengecekan label tidak membuktikan konfigurasi runtime identik dengan file yang sekarang tersimpan.
  - **Batalkan registrasi:** `Detach from RAST` (endpoint admin `POST /api/admin/casa-store/instances/{id}/detach` dengan konfirmasi eksplisit) melepas record dan membersihkan salinan `compose.yaml` dan `.env` milik RAST. Docker, volume, dan AppData asal tidak disentuh. Sampai handover terverifikasi, lifecycle, redeploy, dan uninstall lewat endpoint managed app diblokir; CasaOS tetap mengelola app.
  - **Bukti terisolasi:** test Rust adopsi, regresi managed apps dan worker, dua test HTTP CasaOS Store, Clippy strict, typecheck frontend, 154 test frontend, dan build ke direktori sementara lolos. Docker CLI 29.10.1 membaca label lengkap dari socket Engine simulasi dan Compose v5.8.1 memvalidasi fixture tanpa menghubungi daemon. Ini belum membuktikan kecocokan label yang dihasilkan instalasi CasaOS nyata.
  - **Gate uji runtime:** jalankan versi kandidat RAST dan Docker worker yang cocok di VM terpisah dengan satu app dummy. Bandingkan ID container, waktu start, mount/volume, dan isi berkas sentinel sebelum registrasi, sesudah registrasi, dan sesudah detach. Buktikan worker menghasilkan label yang dibutuhkan untuk Compose yang benar dan menolak project dari sumber lain. Handover lifecycle dan rollback setelah handover tetap memerlukan pengujian tersendiri. Jangan deploy ke host produksi untuk melewati gate ini. Lihat [draf prosedur uji staging](RAST-CASAOS-PHASE5-STAGING.md).
- [x] **Migrasi Share SMB Opt-In (`smb.casa.conf` → draft `smb_shares`, backend + UI):**
  - Selama koeksistensi, `/etc/samba/smb.casa.conf` dibiarkan **tidak tersentuh** sampai tahap cutover.
  - Endpoint `POST /api/admin/storage/casaos/smb-import` + tombol `Stage Draft` di halaman `CasaOS Migration` mengimpor share terpilih dari `smb.casa.conf` ke `smb_shares` dalam status `enabled = false` dan `guestOk = false` (wajib `validUsers` + `host_root` terdaftar, diverifikasi via `smb::map_casa_share_into_root`). Apply ke `/etc/samba/smb.rast.conf` tetap menunggu admin mengaktifkan share tersebut saat `rast-storage-helper` berjalan.
- [ ] **Verifikasi Uji Live Bersama Host/Hardware Nyata:**
  - Jalankan `tests/host-storage-smoke.sh` di host dengan loop device nyata (untuk memverifikasi seluruh 115+ checks termasuk mount & partisi Tahap 3–4 yang sebelumnya belum jalan di VM).

### Kriteria Penerimaan (Acceptance Criteria)
- [ ] Minimal 1–2 app CasaOS yang ada di `/DATA/AppData` berhasil diadopsi dan dikelola (start/stop/logs/open WebUI) langsung dari RAST tanpa kehilangan data.
- [ ] Mount aktif yang diadopsi muncul di `managed_mounts` dan `Host Files` tanpa error `degraded`.
- [ ] Seluruh smoke test live (termasuk loop device dan jalur positif CasaOS) lolos.

---

## Phase 6 — Backup Scope `/DATA`, Verifikasi Integritas & Jalur Rollback

**Tujuan:** Menutup dua gate terakhir yang saat ini memblokir penghapusan CasaOS (`backup-verified` dan jalur rollback di `src/host_storage/casaos.rs`), sehingga transisi bersifat *recoverable*.

**Dependensi:** Phase 4, Phase 5.

### Checklist Implementasi
- [x] **Uji restore filesystem sintetis di staging terisolasi:** `restore_system_snapshot` mengekstrak arsip sintetis ke root staging kosong; konfigurasi CasaOS/Samba dan file state diperiksa di root tersebut, tanpa menulis ke `/` atau `/DATA` live.
- [x] **Perkuat validasi arsip restore:** verifikasi hash arsip, penolakan path traversal, dan penolakan link/berkas khusus pada arsip tar bersarang diuji dengan fixture. Restore staging membatasi dump database dan berkas sementara ke root staging.
- [x] **Verifikasi kode lokal:** `cargo test --tests --no-run`, 18 tes `backup::tests`, Clippy tanpa warning, `cargo test --lib` (702 lulus, 5 diabaikan), `casaos_smb_security` + `storage_helper` (4 lulus), frontend `typecheck`/`test`/`build`, dan `git diff --check` lulus.
- [x] **Lengkapi cakupan uji arsip luar:** `restore_system_snapshot` melakukan pre-validasi arsip luar (`validate_outer_restore_archive`) sebelum menulis ke root staging, dan `full_restore_rejects_outer_symlink_and_special_file_before_extraction` memverifikasi penolakan symlink & FIFO pada arsip terluar tanpa ekstraksi parsial.
- [x] **Uji helper `/DATA` di staging sintetis:** `import_data_archive` di `src/backup/mod.rs` sekarang mencatat `manifest-data.json` ke `manifest.entries`, dan `synthetic_data_helper_backup_verify_dry_run_and_staged_restore` + `synthetic_data_tamper_is_rejected_by_verify_and_dry_run` menguji fixture `/DATA` sintetis (`daemon::create_data_archive` -> paket RAST -> `verify` -> `test_restore` -> staged `restore_system_snapshot` -> deteksi tamper) tanpa menyentuh `/DATA` live.
- [ ] **Status Gate:** Scope `data` tetap nonaktif dan di luar `SCOPES`; gate `backup-verified` dan gate rollback tetap tertutup sampai bukti backup `/DATA` dan rollback CasaOS tersedia.
- [ ] **Perluas Backup Engine (`src/backup/mod.rs`):**
  - Tambahkan scope baru `"data"` (atau `"casa_data"` yang dipetakan sesuai query `scope LIKE '%"data"%'` pada `casaos::removal_readiness`) untuk mem-backup:
    - `/DATA/AppData` (atau daftar bind-mount direktori app teradopsi) dan file Compose/konfigurasi app.
    - Opsional: snapshot konfigurasi CasaOS (`/etc/casaos`, `/var/lib/casaos/db`, `/etc/samba/smb.casa.conf`, daftar service systemd aktif).
  - [x] Pengecualian `/DATA` dapat dikonfigurasi (`backup_data_excludes` / `RAST_BACKUP_DATA_EXCLUDES`, divalidasi di `protocol::normalize_data_excludes` dan diterapkan sebelum traversal di `daemon::create_data_archive_with_excludes`, tercatat di `manifest-data.json` + terverifikasi pada dry-run `test_restore`).
  - [x] Snapshot `system` (`server.tar.gz`) kini menyertakan `var/lib/casaos` (dengan `--exclude='var/lib/casaos/appstore/*'`) bersama `/etc/casaos` & `/etc/samba/smb.casa.conf`, serta menyediakan `inspect_casaos_rollback_archive` + ringkasan `casaosRollback` pada `test_restore` dengan panduan langkah rollback dan uji staging terisolasi.
  - [ ] Aktifkan `"data"` pada `backup::SCOPES` setelah uji backup `/DATA` live dengan `rast-storage-helper` selesai dilakukan.
- [ ] **Mekanisme Restore & Rollback CasaOS (`src/backup/` & `docs/`):**
  - [x] `verify` + dry-run `test_restore` memeriksa arsip `/DATA` dan kelengkapan paket rollback CasaOS pada fixture sintetis.
  - [ ] Verifikasi prosedur rollback end-to-end dengan snapshot live host pada maintenance window.
- [ ] **Aktifkan Gate di `src/host_storage/casaos.rs`:**
  - Perbarui `evaluate_removal_gates` agar gate `rollback-ready` dapat mengevaluasi ketersediaan paket/snapshot rollback yang terverifikasi, bukan hardcoded `false`.

### Kriteria Penerimaan (Acceptance Criteria)
- [ ] Menjalankan backup dengan scope `"data"` menghasilkan `.tar.gz` terverifikasi SHA-256 dan membuat gate `backup-verified` pada `GET /api/admin/storage/casaos/removal-readiness` menjadi `true`.
- [ ] Snapshot rollback CasaOS tersimpan, terverifikasi, dan prosedur rollback sudah diuji pada environment staging.

---

## Phase 7 — Staged Cutover, Decommissioning CasaOS & Kesiapan Rilis Fork

**Tujuan:** Alihkan operasional harian dari CasaOS ke desktop RAST+ menggunakan **shortcut/kartu + Docker worker**. Docker tetap menjalankan container dan kebijakan restart-nya. Pergantian UI tidak memerlukan pemindahan kepemilikan Compose atau pembuatan ulang container. `dev-rastplus` adalah branch default fork ini; tidak ada target PR ke upstream.

**Keputusan owner, 6 Desember 2026:** Container CasaOS sudah bisa dikelola sebagai container Docker, termasuk melalui Dockhand. Nilai khusus CasaOS yang perlu digantikan adalah pengalaman katalog, instalasi, dan akses WebUI. Karena itu, **adopsi penuh (`casa-store adopt`), `handover-autostart`, dan gate `apps-handed-over` dicabut sebagai syarat cutover**. Renderer, `prepare_adoption`, pencocokan identitas, dan kode handover tetap di repo, tetapi bukan bagian jalur cutover ini. Penilaian lama yang mewajibkan adopsi tidak menjadi penghalang lagi. Tahap redefinisi dan pengukuran ini tidak mengubah kode atau host.

**Dependensi:** Phase 6 dan bukti Phase 5 yang tetap relevan untuk storage, mount, dan rollback; bukan kelulusan jalur adopsi aplikasi. Lihat [hasil pengukuran model sederhana](RAST-CASAOS-PHASE5-STAGING.md#phase-7-model-sederhana-shortcut-dan-docker-6-desember-2026).

### Gate model sederhana

| Gate | Bukti lulus yang diperlukan |
|---|---|
| A. Inventaris Docker | Worker RAST melihat semua container, termasuk yang berhenti; cocokkan ID dan state dengan Docker. Inventaris Compose/AppData tanpa container dipisahkan dari workload; jangan membuat container hanya untuk memenuhi inventaris. |
| B. Akses per aplikasi | Setiap workload aktif punya shortcut atau kartu. Jika ada WebUI/layanan yang memang perlu dibuka, verifikasi URL, kepemilikan port, dan akses dari klien; untuk workload headless, kartu status/lifecycle tanpa URL sudah sesuai. Jangan membuka port baru untuk memenuhi gate. |
| C. Lifecycle Docker | Buktikan `logs`, `stop`, dan `start` pada container yang sama melalui worker, termasuk kembalinya WebUI atau health dan tidak adanya perubahan pada workload lain. Uji mutasi di staging atau di jendela yang disetujui; log yang sukses saja tidak meluluskan gate ini. |
| D. Startup setelah reboot | Cocokkan `HostConfig.RestartPolicy` dengan `restart` di Compose native bila ada. Sepakati container yang harus hidup atau tetap berhenti. Buktikan pada reboot terjadwal bahwa Docker menyalakan workload yang diharapkan tanpa CasaOS maupun mesin autostart RAST. Verifikasi juga worker RAST tersedia setelah boot agar pengelolaan tetap bisa dipakai. |
| E. SMB | Ikuti [Jalur B](RAST-CASAOS-PHASE5-STAGING.md#jalur-b-migrasi-enam-share-samba) tanpa perubahan: inventaris, impor nonaktif, uji staging per share, switch include atomik, verifikasi klien, dan rollback. Jadwalkan terpisah dari perubahan workload. |
| F. Katalog instalasi baru | Catat cakupan sumber dan kompatibilitas katalog RAST, lalu uji satu alur pilih → install → jalankan → buka WebUI/kartu di staging. Daftar sumber yang gagal atau template yang tidak kompatibel perlu diselesaikan atau diterima eksplisit oleh owner; tidak perlu mengadopsi container lama untuk menguji katalog. |

### Checklist implementasi dan penerimaan

- [ ] Tautkan bukti backup `/DATA`, rollback CasaOS, dan preservasi storage Phase 6 ke change record. Pastikan mount/port yang dibutuhkan tetap berfungsi. Endpoint `GET /api/admin/storage/casaos/removal-readiness` tetap sumber bukti untuk gate pemulihan/storage yang relevan; pada kode saat ini `ready` masih mencakup gate lama. Jangan mensyaratkan `ready=true` untuk **soft cutover model baru**, memalsukan status adopsi, atau melewati pengamanan endpoint penghapusan.
- [ ] Lengkapi bukti pra-cutover untuk A–E, termasuk rehearsal reboot Docker-only dan switch/rollback Samba di staging. Uji katalog dan catat gap serta keputusan owner untuk F. Dapatkan persetujuan eksplisit atas dampak, jendela, dan rollback sebelum perubahan live; verifikasi reboot live dan akses klien pada observasi Tahap A, bukan pada tahap pengukuran.
- [ ] **Tahap A, soft cutover reversibel:** jalankan Jalur B sebagai perubahan tersendiri. Setelah gate pra-cutover lulus dan owner menyetujui jendela, hentikan/nonaktifkan layanan CasaOS yang disetujui untuk periode observasi; buktikan operasi Docker/RAST, mount, dan SMB tetap berjalan. Rencanakan uji reboot dengan bukti Docker-only. Saat ada regresi, gunakan rollback yang disepakati; jangan hapus container, volume, atau data.
- [ ] **Tahap B, final decommission:** di luar persetujuan saat ini. Rancang dan telaah terpisah kontrak keamanan `POST /api/admin/storage/casaos/remove` agar konsisten dengan gate baru sebelum mempertimbangkan aksi remove. Simpan snapshot state, pertahankan `/DATA` dan artefak Docker/Compose yang masih dibutuhkan, dan minta persetujuan baru.
- [ ] Jalankan `cargo test --lib`, `cargo test --tests`, build produksi frontend, browser tests, dan smoke test storage, katalog, dan Samba sebelum rilis. Catat bukti pasca-reboot dan hasil observasi; operasi harian tidak boleh bergantung pada service CasaOS yang dihentikan.
- [ ] Untuk kesiapan rilis fork, perbarui `CHANGELOG.md`, `docs/API.md`, `docs/HOST_STORAGE.md`, dan dokumentasi katalog/SMB. Pastikan CI berjalan di `dev-rastplus`; selaraskan installer, updater, dan attestation dengan repo fork, lalu uji di staging. Ini bukan izin deploy ke host aktif.
