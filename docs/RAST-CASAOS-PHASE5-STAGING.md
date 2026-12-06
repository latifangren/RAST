# Uji adopsi CasaOS di staging

**Gate adopsi dan detach aplikasi, regresi ownership mount, serta restart dan
detach metadata mount sintetis lulus di staging. Reboot mount diuji dengan
fixture boot khusus VM; remount otomatis oleh RAST dan adopsi mount dengan
provenance CasaOS nyata belum terbukti.**
Uji aplikasi memakai aplikasi dummy di VM CasaOS nyata. Hasil tersebut berlaku
untuk alur API aplikasi, bukan untuk seluruh
[Phase 5](RAST-CASAOS-REPLACEMENT-PLAN.md) dan bukan izin cutover.
[Uji handover autostart dan rollback](#hasil-handover-autostart-dan-rollback--4-desember-2026)
membuktikan transisi metadata yang reversibel pada fixture AppData, tetapi gate
keseluruhan **gagal**: konflik port tidak ditolak dan impor metadata layout
native CasaOS mengembalikan 404. Handover lifecycle nyata, autostart saat boot,
dan penghapusan CasaOS tetap belum terbukti.

## Retry deploy validator (6 Desember 2026)

**LULUS deploy live dan verifikasi pasca-restart (`15:12 WIB`).** Biner live
`/usr/local/bin/rast` diganti dari build `b9cba85` (`3867f2fc...`) ke biner
yang dibangun bersih dari commit
`696d3760e614923a78891af32d3bd2c03d6a0a00` (SHA-256
`b061e115669af18f48cd67e56c53d2cd9ca45669527bdd3bae4ecd1a21d7f3be`,
21.862.200 byte, marker `696d3760e614`). Driver verifikasi memakai commit
`47fa501` dengan baseline baru, backup sebelum swap, serta profil
`validator-fix`.

Bukti utama tersimpan di `/var/backups/rast-validator-retry-20261206T151203+0700/`
(`root`, `0700`): `before.json`, `pre-swap.json`, `backup.json`,
`rast.predeploy` (biner lama `3867f2fc...`), `rast.db`, `rast.quiesced.db`,
`rast.toml`, `deployment.json`, `coexistence-initial.json`,
`worker-restart.json`, `helper-restart.json`, `coexistence-after-restarts.json`,
`h5-live-results.json`, `shortcuts.json`, `h6-comparison.json`,
`live-verification.json`, `http-summary.json`, dan `subchecks.json`.

- **Build dan isolasi source:** Worktree detached `/tmp/rast-claude6-source-696d376`
  pada `696d376` diverifikasi `git diff 696d376 -- . ':!docs'` bersih sebelum
  dan sesudah build. Frontend (`npm run build`, dengan peringatan ukuran chunk
  Vite di atas 500 kB) dan release (`cargo build --release --locked -j 1`,
  5 menit 2 detik) lulus dengan `rast-phase5` dalam status `STOPPED`.
- **Quiescence, swap, dan restart unit:** Koneksi `:8720` nol sebelum swap.
  Setelah swap, ketiga unit aktif dengan `NRestarts=0` dan exe hash baru
  `b061e115...`: `rast.service` PID `1084942`, `rast-worker.service` PID
  `1085087` (socket `op=version`: `protocolVersion=1`, `rastVersion=0.11.0`,
  Docker `29.10.1`), dan `rast-storage-helper.service` PID `1085128`.
  `casaos.service` tetap PID `1331` (`NRestarts=0`), `rast-terminal.service`
  tetap PID `793` (`NRestarts=0`).
- **Storage helper:** Pemeriksaan status sebagai `root` dan `rast` keduanya
  lulus (`exit 0`, `helper_on=true`); caller `nobody` ditolak (`exit 3`,
  `helper_on=false`).
- **Endpoint koeksistensi dan H5 live:** `GET /api/admin/storage/casaos`
  mengembalikan HTTP `200` dengan `dockerAvailable=true` (`detected=true`,
  `appdataReadable=true`) baik sebelum maupun sesudah restart worker dan
  helper. Pada gate H5, `anaconda3` (`1` service), `prowlarr` (`1`), `gopeed`
  (`1`), dan `multica` (`3`) mengembalikan HTTP `200`; `alist` dan
  `big-bear-dockhand` ditolak HTTP `400` sesuai kontrak.
- **Shortcuts dan kesehatan LAN:** Empat shortcut (`alist`, `dockhand`,
  `cloudflared`, `webdav`) dipertahankan dengan ID dan URL identik. Probe
  `GET http://192.168.100.40:8720/healthz` mengembalikan HTTP `200`.
- **Perbandingan H6:** **17/17 PASS**, termasuk `containers`,
  `host_mountinfo_raw_equal`, `web_mountinfo_normalized_equal` (`74` entri
  mentah sebelum dan sesudah, `2` artefak `private_tmp_recreated` untuk `/tmp`
  dan `/var/tmp`, `0` pelanggaran), `migrations` (schema `42`),
  `app_shortcuts_preserved`, dan `running_exe_hashes_match`. Ketujuh container
  Docker tetap `running`, journal CasaOS nol fatal, dan `rast-phase5` tetap
  `STOPPED`.

## Perbaikan driver validator dan investigasi namespace (6 Desember 2026)

**Driver sudah memiliki regresi offline untuk kontrak endpoint, snapshot, dan
rollback. Belum ada swap atau restart live dalam pemeriksaan ini.**
`scripts/deploy-live-harness.py` membaca boolean top-level `dockerAvailable`
dari `/api/admin/storage/casaos`; `/api/bootstrap` tidak diterima sebagai
sumber gate tersebut. Profil `validator-fix` mempertahankan empat shortcut
yang sudah ada, tanpa registrasi ulang atau discovery port container.

- `python3 -I scripts/test-deploy-live-harness.py`: **23 test lulus**.
  Bukti regresi mencakup endpoint benar diterima, endpoint salah ditolak,
  snapshot wajib memakai `hashes` dan menolak drift, serta pembuatan
  `backup.json` dengan `db_metadata` lengkap sebelum simulasi swap gagal.
  Restore metadata diuji dengan `uid`, `gid`, dan mode file sebenarnya;
  metadata tidak lengkap ditolak sebelum ada perintah stop unit.
  Pengerasan rollback menjamin pemanggilan `systemctl start` pada blok
  `finally` saat unit dihentikan, mengumpulkan `preservation_errors` saat
  penyimpanan forward evidence mengalami `OSError` agar restorasi biner dan
  database baseline tidak terhenti, serta memverifikasi bahwa seluruh unit
  berstatus `active` setelah rollback.
- Replay offline `/var/backups/rast-validator-deploy-20261206T134944+0700/`:
  **PASS**, empat shortcut, `db_metadata` lengkap, endpoint benar diterima,
  endpoint salah ditolak, **0 operasi live**. Biner, DB, dan config backup
  diverifikasi SHA-256, dengan `PRAGMA quick_check` pada DB backup.
- `cargo test -j 1`: **836 passed, 0 failed, 5 ignored**. Lima test yang
  diabaikan tetap tidak dijalankan karena membaca host, menjalankan helper
  nyata, atau membutuhkan internet/root; tidak diklaim lulus.
- `cargo clippy -j 1 --all-targets -- -D warnings`: **PASS**.
- Regresi verifikasi HTTP memastikan H5 dijalankan dan empat shortcut
  dipertahankan; kegagalan H6 tetap memicu rollback. Regresi propagation
  secara eksplisit menolak hilangnya flag `master`.

### Temuan read-only propagation LXD

**Perbedaan namespace web terkonfirmasi; penyebab hilangnya `master` belum
terbukti.** Kedua baseline percobaan sebelumnya mencatat mount tmpfs
`0:86`, root `/`, pada `/var/snap/lxd/common/ns` dengan
`rw,relatime shared:1102 master:1089`. Pemeriksaan `/proc/963309/mountinfo`
dalam sesi retry mencatat backing yang sama dengan
`ro,nosuid,relatime shared:958`, tanpa `master`. Mount host pada
`/proc/1/mountinfo` tetap `rw,relatime`, tanpa tag propagation, sesuai snapshot
host lama. Sumber bukti historis adalah `before.json`, `after-rollback.json`,
dan `h6-rollback-checks.json` dalam direktori rollback di atas.

`systemctl show rast.service` mengonfirmasi `ProtectSystem=strict`,
`ProtectHome=yes`, `PrivateTmp=yes`, `PrivateDevices=yes`, dan
`PrivateMounts=no`. Nilai terakhir tidak membuktikan bahwa proses berbagi
namespace mount host; inode namespace host dan web memang berbeda.
Pemeriksaan ini tidak mengubah mount, LXD, fstab, atau sandbox. Tidak ada
pengecualian H6 baru. Izin penambahan mount backup khusus profil Phase 6
menggunakan parameter tersendiri yang tidak diaktifkan profil validator;
regresi membuktikan bahwa preserve shortcut saja tidak memberikan izin itu.
Retry harus memakai baseline fresh dan tetap gagal bila
propagation berubah lagi; temuan ini bukan bukti bahwa perbedaan lama aman.

## Deploy live validator `696d376`: dihentikan dan rollback (6 Desember 2026, 13:49–13:51 WIB)

**TIDAK LULUS deploy. Biner live dikembalikan ke build `b9cba85`, SHA-256 `3867f2fc5a8bc4e74e29c7cc5f5d8e4021724435b606e83c25f33404fb7962c5`.** Kandidat sempat berjalan, tetapi gate HTTP tidak terverifikasi akibat kesalahan driver verifikasi sementara; tidak ada percobaan deploy ulang setelah rollback. H6 setelah rollback **15/16**, dengan satu perbedaan namespace mount web yang tetap dilaporkan, bukan diabaikan agar lulus.

Bukti utama: `/var/backups/rast-validator-deploy-20261206T134944+0700/` (`root`, `0700`): `before.json`, `pre-swap.json`, `backup.json`, `subchecks.json`, `verification-failure.json`, `rollback-result.json`, `after-rollback.json`, `h6-rollback-checks.json`, dan `outcome.json`. Percobaan preflight awal terpisah berada di `/var/backups/rast-validator-deploy-20261206T134751+0700/`; berhenti pada kesalahan nama field snapshot (`files`, seharusnya `hashes`) **sebelum swap/restart/login**. Pemetaan diperbaiki dan kompatibilitas driver diperiksa hanya-baca: **17/17** sebelum mengambil baseline baru. Pemeriksaan preservasi tidak dihapus.

**Build dan backup:** `cargo build --release --locked -j 1` lulus dengan `rast-phase5` tetap `STOPPED`. Working HEAD `4130a49` hanya menambahkan dokumentasi sesudah target `696d376`; `git diff --exit-code 696d376 -- . ':!docs'` bersih, sehingga kode build identik dengan fix yang diminta, bukan checkout terpisah. Kandidat SHA-256 `3cb55d7e9f99b2932d36d41b29c3a73212df17f9a17b16ca93ae8c38a2b68288`, sama dengan biner staging yang sudah diuji. Sebelum swap tersedia `rast.previous` (`21.861.496` byte, hash sesuai biner lama), SQLite backup konsisten `rast.db` (`17.616.896` byte), dan `rast.toml` (`6.309` byte); DB diambil ulang saat web sudah berhenti. DB/config backup mode `0600`.

| Gate | Hasil percobaan ini |
|---|---|
| Baseline H1 dan quiescence | **10 container, 7 running, 3 exited; 4 shortcut; skema 42, quick_check ok; 0 koneksi established `:8720`.** Seluruh 13 unit yang dipantau active dan `NRestarts=0`; baseline/PID lengkap disimpan. Quiescence dan kesamaan baseline diperiksa kembali sebelum stop. |
| Swap dan readiness kandidat | Swap biner atomik; `rast`, worker, dan helper direstart terpisah. Health LAN HTTP `200`, executable web/worker/helper sesuai hash kandidat, worker socket `op=version` berhasil. Helper `storage status` root dan akun `rast` berhasil; akun `nobody` tetap ditolak. Tidak mengubah enablement atau drop-in/config Phase 6. |
| Login dan `dockerAvailable` | Login baru HTTP `200`, tetapi driver salah mencari `features.dockerAvailable` di **`/api/bootstrap`**. Prosedur sukses lama memeriksa field top-level `dockerAvailable` dari **`/api/admin/storage/casaos`**. Assertion driver gagal; ini **bukan bukti `dockerAvailable=false` dari endpoint yang benar**. Endpoint yang benar belum diverifikasi pada kandidat. |
| H5 `anaconda3` dan listing shortcut via API | **Tidak dijalankan**, karena alur berhenti pada assertion sebelumnya. Tidak boleh disebut H5 HTTP `200` atau listing API lulus pada kandidat. Tidak ada registrasi shortcut atau operasi adopt. |
| Rollback | Percobaan rollback otomatis sempat berhenti karena driver tidak menyertakan `db_metadata` yang diwajibkan harness, setelah ketiga unit dihentikan. Ownership/mode DB yang masih ada dicatat (`996:986`, `0600`); rollback dilanjutkan memakai harness asli. Backup DB dipulihkan, biner lama dipasang kembali, tiga unit di-start. Health LAN `200`; worker handshake dan helper root/`rast` lulus; ketiga executable kembali berhash `3867f2fc…`, skema 42/quick_check ok. |
| H6 setelah rollback | **15/16**. Inventaris/state/ID/PID container, identitas, unit di luar tiga RAST yang direstart, enablement, tabel dan migrasi DB, 4 shortcut lengkap, hash file yang dipantau, tambahan hash config/drop-in/CasaOS, metadata direktori persisten, serta mountinfo host sama dengan baseline. Ketiga unit RAST active, `NRestarts=0`; tidak ada fatal CasaOS; koneksi established `:8720` kembali 0. Perbedaan namespace web dijelaskan di bawah. |

PID baseline → setelah rollback: `rast` **553350 → 963309**, worker **553460 → 963307**, helper **553517 → 963308**. PID CasaOS tetap **1331/4288/1598/1150/1261/1364**; Docker **2842**, `smbd` **1438**, `nmbd` **1415**, terminal **793** tetap. Kredensial demo tidak dimasukkan ke driver, evidence, dokumentasi, atau repo; input login hanya diteruskan dalam memori. Pemulihan DB memakai snapshot sebelum login tersebut.

**Satu ketidaksesuaian H6 yang belum diselesaikan:** pada mount namespace proses web RAST, `/var/snap/lxd/common/ns` berubah dari propagation **`shared,master`** menjadi **`shared`** setelah restart/rollback. Normalizer menandainya `propagation_mode_changed`; mountinfo host mentah tetap identik. Artefak PrivateTmp dan pengetatan mount read-only/nosuid dikenali normalizer, tetapi perubahan propagation ini **tidak** diberi pengecualian baru atau ditandai lulus. Tidak mengubah mount, LXD, fstab, maupun konfigurasi sandbox untuk memaksakan kesamaan.

**Keadaan akhir:** biner lama aktif; **fix `696d376` belum menjadi deploy live yang diterima**. Tidak mengubah CasaOS, `/DATA`, container, Samba atau fstab; tidak prune, adopt, menjalankan cutover, atau melanjutkan Phase 7/Jalur B. VM staging tetap `STOPPED`. Penyebab kegagalan driver dan perbedaan namespace dicatat untuk tindak lanjut terpisah; sesi pekerjaan ini berhenti sesudah dokumentasi dan commit/push.

## Phase 7: model sederhana shortcut dan Docker (6 Desember 2026)

**Keputusan owner:** Ganti jalur adopsi dengan **shortcut/kartu + Docker worker**. Container CasaOS sudah bisa dikelola oleh Docker atau Dockhand tanpa memindahkan kepemilikan Compose. Yang perlu digantikan dari CasaOS adalah akses aplikasi lewat desktop dan pengalaman katalog untuk instalasi baru. **`casa-store adopt`, `handover-autostart`, dan gate `apps-handed-over` dicabut sebagai syarat cutover.** Kode adopsi, renderer, pencocokan identitas, dan handover tetap di repo; tidak ada kode yang diubah. Hasil Phase 7.0 dan pilot Prowlarr di bawah adalah catatan historis, bukan penghalang adopsi untuk rencana baru. [Jalur B Samba](#jalur-b-migrasi-enam-share-samba) tetap berlaku tanpa perubahan. Belum ada persetujuan soft cutover atau remove dari tahap ini.

### Pengukuran live hanya-baca (06:37–06:39 WIB)

Worker `ps-all` sebagai akun layanan `rast` mengembalikan **10 container: 7 running, 3 exited**. Set lengkap ID dan state cocok dengan Docker. Worker `container-logs` mengembalikan satu baris untuk masing-masing dari 10 container; isi log tidak dicatat. `docker inspect` menyediakan restart policy dan binding aktual. Untuk delapan container berlabel Compose CasaOS, path di tabel berasal dari `com.docker.compose.project.config_files`; field `services.<service>.restart` dibaca dari file native di `/var/lib/casaos/apps/` dan cocok **8/8** dengan Docker. Dua container EarnApp tidak punya label Compose atau file native yang bisa dicocokkan. Pembacaan shortcut dan katalog via SQLite `mode=ro`; tidak perlu login atau mencatat kredensial.

| Container (ID pendek) | State | Restart Docker | Compose native: app / service (`restart`) | Ekspektasi setelah daemon Docker mulai lagi |
|---|---|---|---|---|
| `alist` (`776c47b44de2`) | Running | `unless-stopped` | `alist / alist` (`unless-stopped`) | Kembali jika tetap running saat shutdown normal |
| `cloudflared` (`4170a2b9bca2`) | Running | `unless-stopped` | `cloudflared / cloudflared` (`unless-stopped`) | Kembali dengan kondisi yang sama |
| `dockhand` (`d69f3c74300b`) | Running | `unless-stopped` | `big-bear-dockhand / app` (`unless-stopped`) | Kembali dengan kondisi yang sama |
| `earnapp` (`db7403dd77fa`) | Running | `unless-stopped` | Tidak ditemukan | Kembali dengan kondisi yang sama |
| `earnapp1` (`71fd739865c5`) | Exited | `no` | Tidak ditemukan | Tidak otomatis kembali |
| `hgi-manager` (`dd98263395a1`) | Exited | `unless-stopped` | `hgi-manager / hgi-manager` (`unless-stopped`) | Jangan hitung sebagai workload yang kembali; tetap off bila telah dihentikan |
| `honeygain-1` (`a86abf5418e7`) | Running | `always` | `honeygain / honeygain` (`always`) | Kembali ketika daemon mulai lagi, termasuk setelah stop manual |
| `honeygain-pot` (`63a2801c0a79`) | Running | `unless-stopped` | `honeygain / honeygain-pot` (`unless-stopped`) | Kembali jika tetap running saat shutdown normal |
| `omniroute_old-omniroute_old-1` (`3793e39958d2`) | Exited | `unless-stopped` | `omniroute / omniroute_old` (`unless-stopped`) | Jangan hitung sebagai workload yang kembali; tetap off bila telah dihentikan |
| `webdav` (`e30a523efbdd`) | Running | `unless-stopped` | `webdav / webdav` (`unless-stopped`) | Kembali jika tetap running saat shutdown normal |

Ekspektasi boot berasal dari [semantik restart policy Docker](https://docs.docker.com/engine/containers/start-containers-automatically/) dan state saat diperiksa, bukan hasil reboot. Penyebab berhentinya dua container `unless-stopped` tidak disimpulkan dari policy. `docker.service` **active/enabled**; `rast-worker.service` **active/disabled**, tanpa dependensi boot langsung dari `rast.service`. Docker bisa menjalankan container tanpa RAST/CasaOS, tetapi akses inventaris/lifecycle RAST setelah boot masih perlu dibuktikan; setujui konfigurasi boot worker sebelum uji. Prowlarr, Gopeed, dan Multica tidak muncul sebagai container live; entri katalog/Compose/AppData tidak dianggap container yang hilang.

### Shortcut, port, dan hasil probe per container running

Probe dari host menuju alamat LAN RAST, tanpa kredensial dan tanpa mengikuti redirect. Uji browser/klien lain belum dilakukan.

| Container | Port aktual dan kandidat akses | Hasil dan gap |
|---|---|---|
| `alist` | Host `5244/tcp` → container `5244/tcp`; `http://192.168.100.40:5244/` | Shortcut **Alist** sudah ada; GET `200`. Port container `5245/tcp` tidak dipublikasikan. |
| `dockhand` | Host `3003/tcp` → container `3000/tcp`; `http://192.168.100.40:3003/` | Shortcut **Dockhand** sudah ada; GET `200`. |
| `cloudflared` | Host network; listener langsung `0.0.0.0:14333`; `http://192.168.100.40:14333/` | **Belum ada shortcut.** GET `200`, halaman Cloudflare; PID listener dicocokkan dengan proses/cgroup container. Bukan NAT/published port Docker. |
| `webdav` | Host `5005/tcp` → container `80/tcp`; `http://192.168.100.40:5005/` | **Belum ada shortcut.** GET `401` dengan challenge autentikasi; OPTIONS `200` dengan header DAV. Endpoint DAV hidup; verifikasi klien berautentikasi masih diperlukan, bukan WebUI terbuka. |
| `earnapp` | Bridge, tidak ada port terpublikasi | **Belum ada shortcut.** Kartu status/lifecycle tanpa URL; jangan buka port. |
| `honeygain-1` | Compose network, tidak ada port terpublikasi | **Belum ada shortcut.** Kartu status/lifecycle tanpa URL. |
| `honeygain-pot` | Compose network, tidak ada port terpublikasi | **Belum ada shortcut.** Kartu status/lifecycle tanpa URL; bisa dikelompokkan dengan `honeygain-1` tanpa menghilangkan kontrol per container. |

Hanya **2** shortcut di DB. Mapping `8090 → 8080/tcp` untuk `hgi-manager` dan `20128 → 20128/tcp` untuk `omniroute_old-omniroute_old-1` hanya konfigurasi container berhenti; tidak dihitung sebagai URL aktif. Tidak ada shortcut yang ditambah.

### Status gate baru dan pekerjaan berikutnya

| Gate | Hasil pengukuran / langkah berikutnya |
|---|---|
| A. Inventaris | **Lulus untuk baseline ini.** Worker dan Docker cocok 10/10. Pertahankan tampilan untuk container stopped serta bedakan dari entri katalog yang belum diinstal. |
| B. Akses aplikasi | **Parsial.** Pertahankan Alist/Dockhand; setelah persetujuan, daftarkan Cloudflared dan tawarkan link WebDAV sebagai layanan berautentikasi, lalu uji dari klien LAN. Audit apakah kartu Docker yang ada cukup untuk EarnApp/Honeygain; bila belum, sediakan kartu tanpa URL, bukan port baru. |
| C. Lifecycle | **Parsial.** Log lulus 10/10. API `start`/`stop` meneruskan ID container yang sama ke worker, tetapi tidak dijalankan live. Jadwalkan uji canary nonkritis, mulai dari staging: log → stop → start → status dan akses pulih, tanpa membuat ulang container. |
| D. Startup | **Policy terukur, reboot belum diuji.** Sepakati tujuh container running yang harus kembali dan tiga exited yang diharapkan tetap off. Selesaikan ketersediaan worker saat boot dan uji Docker-only tanpa layanan CasaOS dalam jendela terpisah. |
| E. SMB | **Belum bermigrasi.** Helper: `includeMode=casaos`, `testparmOk=true`; `smbd` aktif, 6 share CasaOS, file `smb.rast.conf` belum ada. Lanjutkan audit canary dan staging sesuai Jalur B; jangan switch include sekarang. |
| F. Katalog | **Ada fungsi dasar, parity belum terbukti.** Cache RAST berisi **430** template: official **181**, LinuxServer **249**, BigBear aktif tetapi **0** dan sync tercatat gagal. Belum ada instance Casa Store di DB live. RAST mendukung browse/search sumber ZIP, instalasi template kompatibel atau Compose kustom melalui validasi dan Docker, serta tautan WebUI di kartu instance bila port diketahui. Ini terpisah dari `app_shortcuts`; alur install tidak otomatis menambah shortcut desktop generik. Tinjau kegagalan BigBear dan kesenjangan template (bind/port/privilege/policy), lalu buktikan satu alur instalasi baru → kartu → WebUI di staging. Jangan sync/install live pada tahap ini. |

Ringkasan: belum siap soft cutover. Kontrak `removal-readiness` live tidak diubah; `ready` lama masih mencakup `apps-handed-over`. Gunakan daftar gate baru untuk pekerjaan persiapan, bukan untuk melewati pengamanan remove. Tidak ada perubahan container, Samba, `/DATA`, registrasi shortcut, kode adopsi, atau reboot.

### Registrasi shortcut Cloudflared dan WebDAV (6 Desember 2026, 06:46 WIB)

Atas persetujuan owner, fresh login mengembalikan HTTP `200` dan kedua `POST /api/admin/app-shortcuts` mengembalikan `200`. Endpoint dipakai hanya untuk registrasi shortcut; tidak ada pembacaan Compose, adopsi, impor, handover, atau aksi lifecycle. `GET /api/admin/app-shortcuts` sebelum/sesudah mengembalikan `200`, dengan **2 → 4** entri. Seluruh field dua entri lama (Alist dan Dockhand) identik; ID kedua entri baru cocok dengan respons POST. Semua URL absolut HTTP tanpa userinfo atau kredensial.

| Shortcut | URL | Hasil probe ulang |
|---|---|---|
| Alist (lama) | `http://192.168.100.40:5244/` | GET `200` |
| Dockhand (lama) | `http://192.168.100.40:3003/` | GET `200` |
| Cloudflared (baru) | `http://192.168.100.40:14333/` | GET `200`, halaman Cloudflare. Listener `0.0.0.0:14333` milik container di host network; bukan published port Docker. |
| WebDAV (baru) | `http://192.168.100.40:5005/` | Host `5005/tcp` → container `80/tcp`. GET `401` dengan `WWW-Authenticate`, OPTIONS `200` dengan header `DAV`. Ini respons yang diharapkan dari endpoint DAV berautentikasi, bukan WebUI terbuka. Tidak ada uji login DAV atau perubahan autentikasi. |

Pemeriksaan sebelum/sesudah cocok untuk 13 unit (state, PID, waktu mulai, status enablement), 10 container (7 running; state, PID, restart, network, port), hash/mode/pemilik konfigurasi Samba, dan hash mountinfo host. Tidak ada port baru, perubahan container atau Samba, akses pohon `/DATA`, perubahan layanan, atau reboot. Kata sandi, cookie, dan token CSRF tidak ditulis ke artefak atau log verifikasi. Gate akses URL untuk empat endpoint tercatat; kartu untuk workload headless dan uji dari klien LAN masih terbuka. Soft cutover belum dimulai.

### Gate C: uji lifecycle Docker worker di staging (6 Desember 2026, 06:56 WIB)

**Lulus untuk satu canary di VM `rast-phase5`.** VM tidak punya NIC, proxy, folder host bersama, atau socket Docker host; `lxc exec` memakai guest agent. Worker sementara `phase7-lifecycle-worker` dijalankan di guest dengan biner rilis `b9cba85` (SHA-256 `3867f2fc5a8bc4e74e29c7cc5f5d8e4021724435b606e83c25f33404fb7962c5`), socket khusus, dan Docker Unix socket guest. Uji ini memanggil RPC worker langsung, bukan melalui browser atau API admin RAST.

Dua dummy lama hanya menjalankan `sleep` dan tidak punya endpoint HTTP. Dibuat satu fixture nonkritis, `phase7-lifecycle-canary` (`bd6ad097720b3314d2a88d0bbe8f32f5980a2a0b51cb0205f0b0e1d2b832fef5`), dari BusyBox `1.37.0` yang sudah ada di guest (`--pull=never`, `--restart=no`). Fixture menyajikan halaman bermarker `phase7-lifecycle-canary-ready` dan Docker healthcheck; binding hanya `127.0.0.1:18081` guest → `8080/tcp` container.

| Langkah | Bukti |
|---|---|
| Baseline | Worker dan Docker: `running`; Docker: `healthy`; GET `200` dan marker benar. |
| `container-logs` | RPC sukses; satu baris dengan marker startup. |
| `container-stop` | RPC sukses; worker dan Docker melaporkan `exited`, PID `0`, HTTP tidak terjangkau (`5,82` detik dari RPC hingga verifikasi). |
| `container-start` | RPC sukses; worker `running`, Docker `healthy`, GET `200` dan marker pulih (`4,02` detik). Log pasca-start menampilkan dua baris marker. |
| Tidak ada recreate | ID penuh dan `Created=2026-12-05T23:56:28.276716208Z` tetap; hanya `StartedAt` berubah dari `23:56:32.099015937Z` menjadi `23:56:42.218604962Z` pada hari UTC yang sama. Inventaris akhir berisi canary dan dua ID lama saja. |
| Container lain | `phase5browser-dummy-1` (`5cf6b5b1bee4`) dan `phase5dummy-dummy-1` (`606fac20903c`) tetap `exited`. Pembandingan mentah pertama gagal karena urutan `Mounts` dari `docker inspect` berubah antar-pembacaan. Verifikasi hanya-baca atas 32 sampel menemukan dua urutan mentah (salah satunya cocok dengan hash baseline) dan satu hasil setelah mengurutkan `Mounts`. SHA-256 baseline dan hasil yang dinormalisasi: `f2de5eeec116f10078d094c8687cf22a55cb76fef1fd619b61c10a9f808650ac`. Stop/start tidak diulang. |

VM dikembalikan ke `STOPPED` pukul 06:59 WIB; fixture ditinggalkan hanya di guest. Tidak ada aksi lifecycle atau perubahan pada Docker, Samba, `/DATA`, atau layanan live; host live tidak direboot. Bukti ini menutup uji canary staging Gate C, bukan verifikasi lifecycle live atau persetujuan cutover.

### Gate D: uji restart daemon Docker-only di staging (6 Desember 2026, 07:07 WIB)

**Lulus untuk restart daemon Docker di `rast-phase5`; bukan uji reboot atau boot otomatis worker.** Setelah menyalakan guest yang sebelumnya `STOPPED`, enam unit CasaOS guest dihentikan dan di-mask **runtime** sebelum baseline agar tidak dapat ikut menyalakan container. Docker guest `29.1.3` melaporkan `live-restore=false`. Tiga fixture BusyBox yang sudah ada dipakai tanpa pull, recreate, atau port baru. Canary HTTP diubah ke `unless-stopped`, dummy `phase5dummy` ke `always`, dan `phase5browser` dibiarkan `no` serta berhenti. RPC start persiapan sempat melewati batas baca klien 2 detik; inspeksi guest membuktikan keduanya sudah running sebelum baseline, sehingga start tidak diulang. Dua fixture running telah berjalan lebih dari 10 detik saat baseline.

Selama pengukuran hanya `systemctl restart docker.service` dijalankan, tanpa perintah start container setelah restart. Waktu pulih di bawah adalah observasi pertama dari polling, dihitung sejak perintah restart. `StartedAt` dalam UTC.

| Fixture / restart policy | Baseline: state, PID, `StartedAt` | Sesudah restart daemon | Akses / health |
|---|---|---|---|
| `phase7-lifecycle-canary` (`bd6ad097720b`) / `unless-stopped` | `running`, PID `1506`, `2026-12-06T00:06:43.620457119Z` | `running`, PID `2919`, `2026-12-06T00:07:37.034335622Z`; teramati pada `+21,39 s` | Docker `healthy` dan GET `200` dengan marker yang benar pada `+22,63 s` di `127.0.0.1:18081` guest. |
| `phase5dummy-dummy-1` (`606fac20903c`) / `always` | `running`, PID `1604`, `2026-12-06T00:06:47.226825587Z` | `running`, PID `2881`, `2026-12-06T00:07:36.955850549Z`; teramati pada `+21,39 s` | Dummy `sleep`; tidak punya HTTP atau healthcheck. |
| `phase5browser-dummy-1` (`5cf6b5b1bee4`) / `no` | `exited`, PID `0`, `2026-12-04T02:15:39.174668274Z` | Tetap `exited`, PID `0`, `StartedAt` sama | Tidak berlaku. |

Docker PID berubah `929 → 2588`; boot ID guest dan identitas `containerd` (PID `619`) tetap. Semua container mempertahankan ID dan `Created`. Keenam unit CasaOS guest tetap masked/inactive. Worker sementara `phase7-restart-worker` tetap PID `1373` dengan inode socket yang sama: delapan probe klien gagal saat daemon belum tersedia, lalu `version` dan `ps-all` lulus pada `+21,47 s` **tanpa restart worker**. Inventaris worker cocok dengan Docker (tiga ID dan state); `container-logs` kembali membaca marker canary.

Policy kedua fixture dikembalikan ke `no` setelah pengukuran. Guest dimatikan dan terverifikasi `STOPPED` pukul 07:08 WIB; mask CasaOS bersifat runtime, bukan perubahan enablement permanen. Tidak ada mutasi pada Docker, container, layanan, Samba, atau `/DATA` live. Hasil ini membuktikan pemulihan workload oleh daemon Docker dan pemulihan akses worker yang sudah berjalan. Boot otomatis worker, reboot VM/host sebagai skenario pengujian, dan cutover live belum diuji.

### Gate D: boot otomatis worker setelah reboot penuh VM staging (6 Desember 2026, 07:17 WIB)

**Lulus di `rast-phase5`.** Perintah `systemctl reboot --no-wall` dijalankan di dalam guest saja. Boot ID guest berubah dari `a77e70c2-c6b3-4767-96a7-5e5a8f2addab` ke `1ba7f429-cc18-48ef-923d-491375d20c40`; boot ID host live tetap sama. Enam unit CasaOS guest di-mask sebelum baseline dan tidak berjalan setelah reboot. Tidak ada perintah start manual untuk worker atau container setelah reboot.

**Persiapan guest:** `rast-worker.service` awalnya `not-found`; `phase5-reconcile-worker.service` tetap `disabled`. Dipasang `/etc/systemd/system/rast-worker.service` dengan `Wants=` dan `After=docker.service`, `WantedBy=multi-user.target`, dan `ExecStart=/opt/phase7-lifecycle/rast worker` dari biner staging yang sudah ada. Unit di-enable dengan `systemctl enable --now` sebelum reboot. Konfigurasi akhirnya memakai akun sistem khusus `phase7worker` (UID `995`), grup `phase5rast`, grup tambahan `docker`, dan socket `/run/phase7-boot/worker.sock` dengan peer UID `999` (`phase5rast`). Mask CasaOS dibuat persisten sementara agar bertahan melewati reboot. Sebelum baseline, canary diatur `unless-stopped`, dummy `phase5dummy` diatur `always`, dan keduanya dinyalakan. Dummy `phase5browser` tetap `exited` dengan policy `no`.

| Pemeriksaan | Baseline sebelum reboot | Hasil setelah reboot guest |
|---|---|---|
| Worker RAST | `active/enabled`, PID `2281`; socket `0660` milik `phase7worker:phase5rast`, inode `1569`; RPC `version` dan `ps-all` lulus | Systemd menyalakan worker otomatis: `active/enabled`, PID `1491`, `NRestarts=0`; socket kembali dengan mode dan pemilik yang sama, inode `1225`. RPC `version` dan `ps-all` lulus pada **+76,14 detik**; tiga ID dan state cocok dengan Docker. |
| Canary `phase7-lifecycle-canary` (`unless-stopped`) | `running`, PID `1556`, `healthy`, GET `200` dengan marker `phase7-lifecycle-canary-ready` | `running`, PID `1390`, dan GET `200` dengan marker yang sama pada **+74,26 detik** di `127.0.0.1:18081`; `healthy` terkonfirmasi pada **+76,14 detik**. |
| `phase5dummy-dummy-1` (`always`) | `running`, PID `1652` | Kembali `running`, PID `1388`, pada **+74,26 detik**. |
| `phase5browser-dummy-1` (`no`) | `exited`, PID `0` | Tetap `exited`, PID `0`, dan `StartedAt` tidak berubah. |

Waktu di tabel adalah observasi pertama dari polling sejak perintah reboot, bukan waktu persis transisi. Systemd mulai menjalankan worker sekitar **50,70 detik setelah boot kernel guest**. ID dan `Created` ketiga container tidak berubah; Docker memulihkan workload tanpa CasaOS atau mesin autostart RAST.

Setelah pengukuran, ketiga fixture dikembalikan ke `exited` dengan policy `no`, enam mask CasaOS dilepas dan enablement semula dipulihkan, worker staging ditinggalkan `enabled`, lalu VM dikembalikan ke **`STOPPED`** pukul 07:18 WIB. Tidak ada perubahan pada layanan, Docker, Samba, atau `/DATA` live. Worker live tetap `active/disabled`; hasil staging ini bukan verifikasi reboot live atau persetujuan cutover.

### Gate E: uji B1–B4 dan rollback Samba canary di staging (6 Desember 2026)

**Lulus untuk satu canary RW sintetis `magpie` di `rast-phase5`, bukan untuk enam share live.** VM tidak memiliki NIC LAN atau default route. SMB diuji via `127.0.0.1:445` dengan `smbclient` 4.19.5 yang disediakan offline dari paket software versi sama. Daemon `smbd` untuk fixture hanya mendengarkan pada loopback. RAST web guest (`127.0.0.1:18872`) dan storage helper guest dijalankan dalam unit sementara dengan state RAST baru. Tidak ada data, konfigurasi, atau kredensial live yang disalin. Password uji dibuat acak di proses guest; tidak ada nilai password yang disimpan sebagai berkas atau dicatat di sini.

| Langkah | Hasil terverifikasi |
|---|---|
| B1. Inventaris dan baseline | Share sintetis `magpie` mengarah ke `/srv/phase7-smb-canary/share` di ext4 guest, UID/GID `1001:1002`, mode `0755`, tanpa ACL POSIX tambahan; `read only=no`, `browseable=yes`, `guest ok=no`, hanya pengguna dummy `p7smbowner`. Konfigurasi awal guest dicadangkan secara root-only. `testparm` lulus; dengan include CasaOS saja, klien berizin melihat share, membaca seed, menulis/rename/membaca balik/menghapus file dummy. Guest anonim dan pengguna terautentikasi di luar `valid users` ditolak. |
| B2. Impor nonaktif | Setelah root guest disetujui sebagai read-write, `POST /api/admin/storage/casaos/smb-import` mengembalikan HTTP `201` dan `enabled=false`, `guestOk=false`, dengan path canary yang benar. Share tidak muncul di render RAST; klien masih melihat share dari include CasaOS. `smb.conf` dan `smb.casa.conf` tidak berubah pada langkah ini. |
| B3. Saklar atomik | Share uji di-enable di DB, lalu `POST /api/admin/smb/apply` meminta helper merender `smb.rast.conf` sementara include CasaOS masih aktif. Kandidat `smb.conf` dengan tepat satu include RAST lulus `testparm`. File utama diganti dengan rename atomik pada filesystem yang sama dan `smbd` guest di-reload. `GET /api/admin/smb/status` menunjukkan `includeMode=rast`, `testparmOk=true`; byte `smb.casa.conf` tetap identik. |
| B4. Verifikasi klien | Sesi baru melihat komentar canary dari include RAST. Identitas berizin membaca seed dan menyelesaikan put → rename → get → delete pada file dummy; isi round-trip cocok. Guest anonim dan pengguna terautentikasi tanpa izin ditolak dengan `NT_STATUS_ACCESS_DENIED`. |
| Rollback | Include dibalik dengan rename atomik ke CasaOS saja; `testparm` lulus, `smbd` di-reload, dan status kembali `includeMode=casaos`. Sesi klien baru melihat komentar baseline dan mengulang tes akses yang sama, termasuk penolakan guest/nonmember. Isi seed dan `smb.casa.conf` sintetis tetap utuh. |

Percobaan pertama berhenti setelah B1 karena password admin RAST dummy tidak memenuhi aturan kompleksitas; konfigurasi guest dipulihkan dan belum ada switch. Percobaan berikutnya lulus B1–B4 dan rollback dengan password dummy yang memenuhi aturan. Setelah selesai, `smb.conf` asli guest dipulihkan dengan byte/mode/pemilik yang sama; include sintetis, akun dummy Samba/Unix, data dummy dan state RAST sementara dihapus, serta unit RAST uji dihentikan. RAST staging yang dipakai pada Gate D tidak diubah. `rast-phase5` diverifikasi **`STOPPED`** pukul 07:36 WIB. Tidak ada perubahan Samba, share, layanan, container, atau `/DATA` live; host tidak direboot.

**Masih terbuka sebelum Gate E dinyatakan siap untuk live:** validasi kelima share lainnya dan sempitnya cakupan `magpie` asli, keterikatan mount/ACL aktual (termasuk home, FUSE dan path tumpang tindih), penolakan write pada share RO (canary ini RW), serta pengujian klien LAN nyata, termasuk reconnect. Pengujian tersebut memerlukan fixture yang mewakili masing-masing kasus dan klien uji pada jaringan staging yang diizinkan, lalu baseline dan jendela perubahan live yang disetujui terpisah. Tidak ada switch live dari hasil ini.

### Gate F: instalasi katalog offline tertahan di staging (6 Desember 2026)

**Tertahan sebelum install.** VM `rast-phase5` tetap terisolasi tanpa NIC LAN atau default route. Enam DB staging yang sudah ada masing-masing berisi `0` template Casa Store. Pada sesi RAST guest sementara dengan DB terpisah, `GET /api/admin/casa-store/apps`, pencarian `?q=gopeed`, dan daftar `instances` masing-masing mengembalikan HTTP `200` dengan `0` entri. Ketiga sumber sudah terdaftar tetapi cache guest kosong. `GET /api/admin/casa-store/apps/official%3Agopeed` mengembalikan `404`. Pemeriksaan ini lewat API; tampilan browser belum diuji.

| Langkah | Hasil |
|---|---|
| Cari dan pilih template | Cache katalog rujukan live dibaca tanpa perubahan atau penyalinan ke guest: **181** official + **249** LinuxServer; BigBear **0** dengan galat sync tercatat. Tidak satu pun dari 430 template merujuk BusyBox, dan tidak ada yang semua image-nya cocok dengan cache guest. |
| Preflight image kandidat | Kandidat **Gopeed** dari sumber official memakai `docker.io/liwei2633/gopeed:v1.9.3`. `docker image inspect` di guest mengonfirmasi image tersebut tidak ada. Satu-satunya image guest adalah `busybox:1.37.0`, yang merupakan fixture, bukan image kandidat. |
| Install → running → port → kartu/WebUI | **Tidak diuji.** Tidak ada sync, pull, POST install, container baru, publish port, atau pembuatan kartu. Tidak ada pengganti sintetis yang dihitung sebagai bukti instalasi katalog. |

Untuk melanjutkan tanpa membuka NIC guest, sediakan jalur staging yang didukung untuk memuat template katalog asli serta image dengan tag/digest dan arsitektur yang cocok (misalnya transfer arsip image yang diverifikasi). Lalu ulangi pencarian, detail, instalasi, inspeksi container/port, kartu di UI RAST, dan probe WebUI. BigBear dan kesetaraan katalog tetap belum terverifikasi.

Unit probe dan DB sementara dihapus; cache image dan tiga fixture Docker guest tetap sama. VM dikembalikan ke **`STOPPED`** pukul 07:45 WIB. Tidak ada mutasi pada layanan, container, Samba, atau `/DATA` live, dan host tidak direboot.

### Gate F: Gopeed disiapkan offline, instalasi tertahan oleh validasi Compose (6 Desember 2026)

**Template dan image tersedia di guest; instalasi template official belum lulus.** Template `official:gopeed` (`liwei2633/gopeed:v1.9.3`, port `9999/tcp`) diambil dari cache katalog official live dengan SQLite `mode=ro` dan `query_only`. Hanya satu template dan metadata publik terpilih ditransfer; tidak ada DB utuh, kredensial, atau AppData live yang disalin. `compose_yaml` utuh memiliki SHA-256 `d02284e96f2f78664e69bb880b979995daea4c4d2a39b55c0f4fc163e276c0f3`. Template dimuat ke DB uji terpisah di guest, tanpa sync jaringan.

Image tidak ada di cache Docker live saat preflight. Image dipull sekali hanya untuk transfer, lalu `docker image save --platform linux/amd64` dialirkan ke arsip root-only guest. Arsip `44.499.456` byte memiliki SHA-256 `977b499c81d4a97283a0278429acc4cb145d68eca83ec9e17352b8cc5048fa9f` di sisi pengirim dan penerima. Sesudah `docker image load`, digest manifest **`linux/amd64`** sama di live, arsip, dan guest: `sha256:3823990a4dad4ec8988c3952483aad6eecdc41b4174bfd061976c6dab55656c1`; daftar layer `RootFS` juga cocok. Perbandingan awal atas digest default tidak cocok karena live mencatat indeks registry multi-platform (`sha256:3ad6274077eb81282f0782efb9824783bb2f969c3a4ce966f0d959cc53c23eae`), sedangkan guest memuat manifest platform yang dipilih, bukan indeks tersebut. Tag yang baru dipull dihapus dari live setelah digest platform terverifikasi; pemeriksaan akhir mengonfirmasi tag tidak ada dan tidak ada container Gopeed live.

| Langkah | Hasil |
|---|---|
| Cari → detail → schema | **Lulus lewat API RAST staging.** Pencarian `q=gopeed` menemukan satu entri `official:gopeed`. Detail dan schema mengembalikan HTTP `200`. |
| Install template tanpa konfirmasi | HTTP `400`: `admin override confirmation required` untuk bind bersama `/DATA/Downloads` di guest. Direktori guest tersebut diperiksa kosong. |
| Install dengan konfirmasi standar | Dicoba dengan `overrides.approveOverrides=true`, tanpa mengubah template atau melonggarkan policy. HTTP `400`: `compose key 'privileged' is not allowed for managed applications`. Template official menyertakan `privileged: false`, tetapi validator managed Compose menolak keberadaan key itu. |
| Container → port → kartu → WebUI | **Tidak diuji.** Tabel `apps` dan `casa_app_instances` di DB uji tetap kosong; tidak ada container Gopeed, listener `:9999`, AppData Gopeed, atau kartu yang bisa diverifikasi. Tidak ada retry dengan template modifikasi. |

Langkah berikutnya adalah meninjau kompatibilitas `privileged: false` tanpa melonggarkan larangan `privileged: true`, lalu mengulang Gate F dari template official hingga kartu dan WebUI. Unit, DB, dan sesi uji sementara dibersihkan. Template dan arsip yang terverifikasi serta image yang sudah dimuat dipertahankan **hanya di guest** untuk uji berikutnya. `rast-phase5` kembali **`STOPPED`** pukul 07:58 WIB. Selain pull dan penghapusan tag sementara yang diotorisasi, tidak ada perubahan pada live; inventaris Docker tetap 10 container, 7 running.

### Gate F: fix validator dan retest Gopeed lengkap (6 Desember 2026, 08:33–08:34 WIB)

**Alur katalog → container → kartu Installed → WebUI lulus di staging setelah fix `696d376`.** Blocker `privileged: false` pada percobaan 07:59 WIB di atas sudah terselesaikan. Hasil ini terbatas pada template `official:gopeed`; bukan bukti parity semua katalog, bukan instalasi live, dan bukan izin cutover.

**Tahap 1 — repo lebih dahulu:** commit `696d376` (`fix(compose): accept explicit non-privileged services`) sudah di-push ke `origin/dev-rastplus` sebelum build staging. Perubahan hanya pada `src/docker/compose.rs`, tetapi menyentuh **dua lapisan validator**: pemindai teks Compose mentah dan pemeriksaan JSON hasil normalisasi. Pemindai menerima literal `privileged: false` (termasuk komentar YAML setelahnya), sedangkan normalisasi menerima boolean `false` atau field absen. `privileged: true` tetap ditolak; string/angka/null/substitusi variabel tidak diberi pengecualian. Larangan `env_file`, `include`, `extends`, dan `volumes_from` tetap berlaku. Tidak ada pelonggaran privilege atau perubahan kode adopsi.

- Dua unit test baru menguji arah penerimaan boolean `false` dan penolakan nilai tidak aman/non-boolean pada kedua lapisan.
- `cargo test --locked --lib -j 1 'docker::compose::tests'`: **15 passed, 734 filtered out**. Ini suite validator Compose terarah, **bukan seluruh test suite**.
- `cargo clippy --locked --lib --tests -j 1 -- -D warnings`: **lulus**, tanpa warning.
- Build release diserialkan dengan VM staging tetap mati. Biner dari fix tersebut memiliki SHA-256 `3cb55d7e9f99b2932d36d41b29c3a73212df17f9a17b16ca93ae8c38a2b68288`; salinan guest `/opt/phase7-gopeed-fix/rast` cocok hash. **Tidak disalin ke `/usr/local/bin/rast` live.**

**Tahap 2 — guest `rast-phase5` saja:** guest tetap tanpa NIC eksternal/default route. Memakai ulang template, arsip image, dan image `linux/amd64` yang sudah tersedia; hash template `d02284e96f2f78664e69bb880b979995daea4c4d2a39b55c0f4fc163e276c0f3`, hash arsip `977b499c81d4a97283a0278429acc4cb145d68eca83ec9e17352b8cc5048fa9f`, dan image ID `sha256:3823990a4dad4ec8988c3952483aad6eecdc41b4174bfd061976c6dab55656c1` diverifikasi lagi. Tidak ada pull/sync katalog baru di live.

| Langkah | Bukti staging |
|---|---|
| Cari → detail → schema | Ketiganya HTTP `200` untuk `official:gopeed`. |
| Konfirmasi standar | Install tanpa konfirmasi ditolak HTTP `400` (`admin override confirmation required` untuk bind Downloads). Dengan `overrides.approveOverrides=true`, HTTP `200`; pemeriksaan bind tetap aktif, bukan bypass validator. |
| Deploy lewat worker | Job `70c3b548-3cbc-47ef-9cc5-47517e4801e3`, slug/project `gopeed`; instance mencapai `running`, `adoptedFromCasaos=false`. |
| Container dan port | Container `b89ecd82aae2` running; image ID sesuai; `HostConfig.Privileged=false`; `9999/tcp` terpublikasi sebagai host port `9999` (IPv4/IPv6 di guest). |
| WebUI langsung | `GET http://127.0.0.1:9999/` **HTTP `200`**, marker `<title>Gopeed</title>`. |
| Desktop → kartu | Headless Chrome membuka desktop RAST guest, double-click **CasaOS App Store**, lalu tab **Installed**: kartu **Gopeed**, status **running**, port **9999**, tombol **Open** aktif. |
| Kartu → WebUI | Klik **Open** dengan browser user gesture membuka tab `http://127.0.0.1:9999/`; judul dokumen **Gopeed** terverifikasi. |

Browser berjalan di host melalui relay HTTP loopback sementara menuju guest, bukan ke layanan live. Sesi admin sintetis hanya diteruskan ke relay RAST guest `18872`, tidak ke Gopeed. Autentikasi, API instalasi, dan probe HTTP dilakukan di guest; browser memverifikasi navigasi desktop/kartu dan tautan WebUI. Startup Chrome awal sempat macet pada harness; verifikasi akhir berhasil dengan profil sementara dan `--password-store=basic --disable-extensions`, tanpa perubahan kode frontend.

**Batasan kartu desktop:** yang terbukti adalah kartu aplikasi di **CasaOS App Store → Installed**, dibuka dari ikon Store di desktop RAST. **Ikon Gopeed langsung pada desktop tidak otomatis dibuat**; tabel `app_shortcuts` staging tetap **0**. Tidak ada shortcut yang didaftarkan manual untuk menyamarkan perbedaan ini. Bila syaratnya ikon Gopeed langsung di desktop, bagian tersebut **belum terpenuhi**.

**Cleanup pukul 08:34 WIB:** hentikan unit transient `phase7-gopeed-web`/`phase7-gopeed-worker`, jalankan Compose down untuk project fixture Gopeed, hapus sesi sintetis, state `/srv/phase7-gopeed`, dan `/DATA/AppData/gopeed` **di guest saja**. `/DATA/Downloads` guest tetap kosong; port guest `9999`/`18872` tidak lagi listen. Tiga container fixture lama tetap ada dan `exited`. Template/arsip/image offline dan biner fix staging dipertahankan untuk reproduksi. VM kembali **STOPPED**.

**Pemeriksaan live hanya-baca setelah retest:** tetap **10 container (7 running, 3 exited)** dengan ID/state yang sama; image tag Gopeed tidak ada. SHA-256 `/usr/local/bin/rast` tetap `3867f2fc5a8bc4e74e29c7cc5f5d8e4021724435b606e83c25f33404fb7962c5`. `rast`/worker tetap active sejak 05:04:49/05:04:50 WIB (PID `553350`/`553460`); Docker dan `smbd`/`nmbd` tetap active dengan PID `2842`/`1438`/`1415`. Health endpoint terikat LAN `http://192.168.100.40:8720/healthz` HTTP `200` (`ok`); percobaan ke loopback host `127.0.0.1:8720` tidak tersambung, bukan kegagalan endpoint LAN. Tidak ada deploy fix, instalasi Gopeed, perubahan layanan/container/Samba/`/DATA`, atau reboot host live. Tidak dilakukan pemindaian ulang hash seluruh `/DATA` live pada retest ini.

## Phase 7.0: penilaian cutover live pada 6 Desember 2026

**Catatan historis:** Ini hasil penilaian sebelum keputusan model sederhana di atas. Gate adopsi lama tidak lagi menjadi syarat cutover.

**Penilaian selesai; Tahap 7.A tertahan sebelum perubahan host.** Pemeriksaan live mulai pukul 05:26 WIB pada RAST `b9cba85` menghasilkan HTTP `200` untuk `GET /api/admin/storage/casaos/removal-readiness`, dengan verdict `ready=false`. Phase 6 sudah membuktikan backup dan rollback, tetapi belum membuktikan bahwa RAST dapat mengambil alih aplikasi dan Samba live.

| Gate `removal-readiness` | Hasil | Bukti live |
|---|---|---|
| `backup-verified` | Lulus | Helper memverifikasi kembali arsip `/DATA`, manifest, dan bukti restore staging Phase 6. |
| `rollback-available` | Lulus | Arsip rollback CasaOS, manifest, biner asli, dan rehearsal staging terverifikasi kembali. |
| `mounts-adopted` | Lulus | Tidak ada mount non-`/DATA` yang diklasifikasikan milik CasaOS. Daftar `adoptedMounts` kosong; ini bukan bukti bahwa mount pernah diadopsi. |
| `apps-handed-over` | **Gagal; memblokir 7.A** | Coexistence report mencatat `20` entri AppData dan `0` impor. Belum ada autostart yang diserahterimakan melalui alur impor/handover. Shortcut Alist dan Dockhand hanya tautan UI, bukan handover. |
| `data-preserved` | Lulus | `/DATA` hadir. Gate ini mengecek keberadaan path, bukan meng-hash ulang isinya. |
| `explicit-confirmation` | `false` sesuai desain | GET readiness tidak memberi otorisasi penghapusan; konfirmasi terpisah hanya berlaku untuk Tahap 7.B. Tidak ada permintaan penghapusan. |

Pemeriksaan tambahan dari [PLAN.md Phase 7](RAST-CASAOS-REPLACEMENT-PLAN.md#phase-7--staged-cutover-decommissioning-casaos--kesiapan-rilis-fork):

- **Konflik port:** report coexistence HTTP `200`, `dockerAvailable=true`, dan `portConflicts=[]`. Pemindaian tidak melaporkan konflik saat penilaian; ini bukan uji bahwa semua aplikasi bisa start setelah handover.
- **Samba live:** status helper, preview CasaOS, dan daftar share RAST masing-masing HTTP `200`. `smbd` aktif dan `testparmOk=true`, tetapi `includeMode=casaos`, preview membaca `6` share CasaOS, RAST mengelola `0` share, dan `smb.rast.conf` belum ada. Ini pemeriksaan status dan validasi konfigurasi saat ini, bukan smoke test akses share dari klien atau bukti takeover oleh RAST.
- **Baseline dan preservasi:** login baru dan `/healthz` HTTP `200`; perbandingan sebelum/sesudah menunjukkan state/start time/restart count container dan status/PID layanan yang dipantau identik (`7` dari `10` container berjalan). Hash mountinfo host, biner RAST/CasaOS, `fstab`, dan konfigurasi Samba yang ada tidak berubah.

**Keputusan 7.A:** tidak dimulai karena gate aplikasi merah. Langkah freeze literal pada PLAN.md juga meminta stop/disable CasaOS dan perubahan include Samba, keduanya di luar izin penilaian ini. Tidak dilakukan impor/handover, perubahan konfigurasi, reboot, maupun perubahan `/DATA`; tidak ada langkah cutover yang perlu di-rollback. Sebelum menjadwalkan ulang 7.A, perlu rencana dan persetujuan terpisah untuk impor/handover aplikasi dan verifikasi takeover SMB, dengan baseline, verifikasi, dan rollback masing-masing.

**7.B tidak dimulai.** Tidak ada POST removal, stop/disable/uninstall layanan CasaOS, atau penghapusan data.

## Phase 7, Jalur A: pilot Prowlarr tertahan di staging (6 Desember 2026)

**TERTAHAN pada baseline A1 dan prasyarat identitas A2.** Pemeriksaan sekitar 05:44 WIB mengikuti rencana `20e6209` dan hanya dijalankan di VM `rast-phase5`. VM tidak memiliki NIC, folder host, atau socket Docker host yang dibagikan; hanya disk root guest dan volume blok staging khusus VM. Hostname guest dikonfirmasi sebelum inventaris Docker dibaca dari socket lokal guest.

| Langkah | Hasil dan bukti |
|---|---|
| A1. Baseline | Inventaris seluruh container staging, termasuk yang berhenti, hanya berisi `phase5browser-dummy-1` (`5cf6b5b1bee4`) dan `phase5dummy-dummy-1` (`606fac20903c`). Keduanya `exited`, memakai `busybox:1.37.0`, berlabel service `dummy`, `oneoff=False`, dan memiliki project serta path Compose masing-masing yang bukan Prowlarr. `/var/lib/casaos/apps/prowlarr`, `/var/lib/casaos/apps/prowlarr/docker-compose.yml`, dan `/DATA/AppData/prowlarr` tidak ada di guest. Tidak ada state/health, digest, port, jaringan, mount, atau dependensi Prowlarr yang bisa dicatat. |
| A1. Backup dan uji restore | **Tidak dijalankan:** Compose, konfigurasi/DB, dan data Prowlarr tidak tersedia di staging. Tidak ada arsip, checksum, atau hasil restore per app. |
| A2. Identitas, impor dan adopsi | **Tertahan:** tidak ada container Prowlarr yang bisa dicocokkan dengan project, working directory, config file, dan service non-one-off yang disyaratkan. Tidak ada impor metadata Host Storage maupun registrasi instance terkelola Casa Store; tidak ada ID untuk keduanya. Tidak dibuat container pengganti. |
| A3. Lifecycle dari RAST | **Tidak dijalankan:** WebUI, log Prowlarr, dan stop/start tidak diuji karena prasyarat A2 tidak terpenuhi. |

VM dikembalikan ke `Stopped` dan statusnya diverifikasi. Tidak ada perubahan pada container staging, dan Docker, CasaOS, Samba, serta `/DATA` live tidak diakses. Pilot ini bukan bukti adopsi, lifecycle, atau kesiapan cutover. Uji hanya dapat dilanjutkan di staging terisolasi yang sudah memiliki instance Prowlarr dengan identitas Compose yang dapat diverifikasi.

## Phase 7, Jalur A: penyiapan Prowlarr asli di staging (6 Desember 2026)

**TERTAHAN sebelum arsip dan transfer.** Compose native dibaca dari live tanpa perubahan. Pemeriksaan menemukan `ApiKey` terisi dalam AppData, sehingga tidak dibuat salinan atau arsip baru yang akan menyimpan kredensial. Hanya keberadaan field yang dicatat, bukan nilainya. Selain itu, image yang dibutuhkan tidak tersedia di VM terisolasi.

| Pemeriksaan | Hasil |
|---|---|
| Sumber Compose | `/var/lib/casaos/apps/prowlarr/docker-compose.yml`, `15.444` byte. SHA-256 awal dan akhir sama: `dbd998f792d0b1342be1b12ab9961c487ff126adde37504c541b39fc152a8b9b`. Project, service, dan nama container: `prowlarr`; image `linuxserver/prowlarr:latest`; port `9696/tcp`; bind `/DATA/AppData/prowlarr/config` ke `/config`; network mode `bridge`. |
| Sumber AppData | `/DATA/AppData/prowlarr`: `630` berkas reguler, `9` subdirektori, `83.506.926` byte ukuran logis, sama pada kedua pemeriksaan. Tidak dihitung checksum arsip karena arsip tidak dibuat. |
| VM dan image | Hostname guest `rast-phase5` terverifikasi; VM tetap tanpa NIC, folder host, atau socket Docker host. Docker guest aktif (`29.1.3`, Compose `2.40.3`); cache hanya berisi `busybox:1.37.0`. Tag native Prowlarr tidak ada di Docker guest, dan tidak ditemukan image Prowlarr bertag di live. Tidak ada pull dan tidak ada perubahan jaringan. VM dikembalikan ke `Stopped`. |
| Transfer dan runtime | Tidak ada transfer, hash tujuan, `compose up`, container staging Prowlarr, atau bukti WebUI/health. A2/A3 tidak dijalankan. |

Pemeriksaan live hanya baca. Total container tetap `10`, tidak ada container Prowlarr live, dan pemeriksaan penutup menunjukkan `7` container berjalan serta `13` layanan yang dipantau aktif. Hash Compose dan inventaris AppData di atas cocok sebelum/sesudah; pemeriksaan ini tidak mencakup perbandingan PID/start time setiap layanan atau hash seluruh `/DATA`. Tidak ada perintah mutasi untuk layanan, container, Samba, CasaOS, atau `/DATA` live.

Untuk melanjutkan tanpa menyalin kredensial live, diperlukan persetujuan atas salinan AppData yang disanitasi dan penyediaan image melalui transfer offline, tanpa membuka jaringan guest. Compose asli tidak perlu diganti.

## Phase 7: rencana impor aplikasi dan migrasi Samba

**Status: rencana saja, belum dieksekusi.** Baseline rujukan adalah penilaian `b8fbfd0`: 20 entri AppData, 0 impor, 6 share CasaOS, 0 share RAST, dan `includeMode=casaos`. Sebelum eksekusi, ambil baseline segar dan minta persetujuan owner untuk daftar objek, dampak, jendela pemeliharaan, batas waktu verifikasi, dan rollback. Latih app dan Samba di staging terisolasi dulu; jangan gabungkan perubahan app dan switch Samba dalam satu jendela live. Tidak ada bagian rencana ini yang mengizinkan 7.B atau penghentian/penonaktifan CasaOS.

### Jalur A: impor dan handover per aplikasi

**Historis; digantikan model sederhana di atas.** Jangan lanjutkan pilot adopsi sebagai syarat cutover. Jalur B di bawah tetap aktif.

**Urutan kandidat:** `prowlarr` (canary) → `gopeed` → `multica` (multi-service, terakhir). Ketiganya sudah lolos `prepare_adoption`, tetapi itu hanya validasi dokumen Compose. Baseline sebelumnya tidak menemukan container untuk ketiganya. `GET /api/admin/casa-store/adopt/{app}/plan` juga memerlukan kecocokan identitas Docker: project, working dir, config file, dan container non-one-off untuk setiap service. Bila masih tidak ada atau tidak cocok, tandai **tertahan**; jangan menciptakan container untuk meloloskan adopsi. App berikutnya boleh dinilai read-only, tetapi jangan promosi pilot lain tanpa keputusan owner. Untuk 20 entri AppData, bedakan workload aktif, lama/tidak dipakai, dependensi, dan entri non-app; rekonsiliasi juga container yang tidak berasal dari inventaris AppData. Setiap entri punya keputusan dan bukti sendiri, bukan impor massal.

| Langkah | Gate masuk | Aksi yang direncanakan dan bukti lulus | Jangan lakukan |
|---|---|---|---|
| A1. Baseline aplikasi | Backup Phase 6 dan rollback masih valid; app, dampak henti, serta pemilik lifecycle disetujui. | Catat ID dan label project/service, state/health, start time, restart policy/count, image digest, port, jaringan, mount sumber/target, serta dependensi. Catat hasil WebUI awal dan ambil backup konsisten per app untuk Compose, konfigurasi/DB aplikasi dan data terkait, dengan checksum dan uji restore staging. Preview mapping H5 dan rencana adopsi; hentikan jika ada konflik port, identity mismatch atau akses data yang tidak aman. | Jangan catat `.env`, credential, token, dump log mentah, atau ubah AppData, image, port, dan restart policy. |
| A2. Impor dan adopsi | A1 lulus dan identitas container nyata terverifikasi. Hanya satu app, dengan rollback sudah dilatih. | Bedakan impor metadata Host Storage (`casaos_app_imports`) dari pendaftaran instance terkelola Casa Store; jika keduanya diperlukan, catat ID masing-masing dan verifikasi tautan ke project yang sama. Bukti lulus: mapping benar, lifecycle masih di CasaOS, dan ID container, state, port, mount dan hash file sumber tidak berubah setelah registrasi. | Jangan anggap impor metadata memiliki kontrol lifecycle. Jangan gunakan install ulang, override kebijakan, update template, pull/recreate, atau deploy project kedua. |
| A3. Uji lifecycle dari RAST | Instance terkelola cocok dengan baseline, worker sehat, dan henti sementara disetujui. Uji staging dulu. | Dari UI RAST, buka WebUI dan lihat log yang sesuai dengan container target; uji stop lalu start **container yang sudah ada**. Catat ID job/status akhir, timestamp dan ringkasan log tersanitasi, ID container yang sama, health, port, mount, serta WebUI pulih dalam batas waktu. Verifikasi app lain tidak berubah; bila app awalnya stopped, kembalikan ke state stopped setelah uji. | Jangan jalankan lifecycle dari dua pengelola sekaligus, gunakan `down`, hapus volume, atau ganti container jika start/stop gagal. |
| A4. Autostart dan reboot | A3 lulus. Mekanisme startup yang didukung sudah ditetapkan, diuji di staging, dan punya satu pemilik; persetujuan reboot terpisah tersedia. | Rekam kebijakan startup lama, cara mengembalikannya, mekanisme baru dan urutan Docker/worker/mount. Di staging, verifikasi boot tanpa start manual: boot ID, log pemicu startup, kesiapan worker, satu instance per service, health/log/WebUI, dan tidak ada drift path/port. Baru rencanakan pengujian live dengan kriteria yang sama. Catat handover hanya setelah per-app CasaOS autostart benar-benar dialihkan dan rollback siap. | `handover-autostart` hanya mencatat attestasi, bukan menonaktifkan CasaOS autostart atau menjalankan app. RAST belum mempunyai mesin autostart di alur ini dan worker live sebelumnya `disabled` untuk boot; jangan anggap startup container karena restart policy Docker sebagai bukti bahwa RAST memulainya. Bila mekanisme startup belum terbukti, jangan handover atau reboot live. |

**Alist dan Dockhand tetap registration-only.** Pertahankan dua shortcut yang sudah terdaftar (`:5244` dan `:3003`). Pada jendela yang disetujui, verifikasi Open WebUI dari RAST dan bahwa ID, state dan port container tidak berubah. Bila tautan salah, rollback hanya entri shortcut ke nilai baseline (atau lepaskan entri baru); jangan sentuh lifecycle. Jangan paksa app yang ditolak kebijakan masuk adopsi, dan jangan hitung shortcut sebagai pemenuhan `apps-handed-over`. Jika app ini tetap diperlukan tanpa jalur migrasi yang didukung, cutover tetap tertahan.

**Rollback per app:** hentikan rollout saat ada perubahan tak terduga, job gagal, WebUI/health tidak pulih, port bertabrakan, atau boot tidak memenuhi batas waktu. Jika baru impor/registrasi, `detach` instance teradopsi (bukan uninstall), lalu lepaskan metadata impor yang dibuat pada jendela itu bila perlu. Jika lifecycle atau autostart sempat diubah, hentikan hanya mekanisme startup baru untuk app itu, jalankan `revert-autostart` bila sudah dicatat, dan pulihkan kebijakan startup CasaOS serta state running/stopped awal dengan pengelola asal; `revert-autostart` sendiri hanya mengembalikan catatan. Verifikasi kembali ID, mount, port, akses WebUI, dan workload lain. Restore data hanya bila terbukti rusak, dari backup app yang terverifikasi dalam jendela terpisah; jangan overwrite `/DATA` atau memulihkan seluruh DB RAST untuk satu app. Catat bukti rollback sebelum mempertimbangkan app berikutnya.

### Jalur B: migrasi enam share Samba

**Urutan pemeriksaan, impor nonaktif, dan uji staging per share** (nama dari inventaris sebelumnya; cocokkan lagi dengan preview segar):

1. `magpie`: calon canary hanya jika ekspornya sempit, lokal, dan nonkritis; verifikasi batas direktori dan akses tim yang sah.
2. `hdd2_HDD`: pastikan volume terpasang dengan identitas yang benar dan tidak jatuh ke direktori kosong ketika disk lepas.
3. `hdd2_HDD-1`: periksa bahwa ekspor tidak mengekspos direktori backup/recovery, kredensial atau root yang lebih luas dari kebutuhan.
4. `ubuntu`: verifikasi apakah ini home/protected path, serta UID/GID dan batas sandbox. Bila tidak dapat dipetakan secara aman, tahan; jangan longgarkan sandbox.
5. Share Google Drive pada inventaris: verifikasi mount remote/FUSE, namespace helper, izin efektif dan perilaku saat mount unavailable. Jangan export direktori fallback atau pindahkan data sebagai jalan pintas.
6. `mnt`: terakhir karena nama ini dapat mewakili parent yang bertumpang tindih dengan beberapa share. Petakan path aktual dan audit seluruh cakupan; jika terlalu luas, minta keputusan owner untuk cakupan baru sebelum meneruskan.

Urutan ini bukan asumsi path atau hasil validasi. Bila canary tidak memenuhi gate, hentikan aksi mutasi sampai alternatif yang memenuhi gate disetujui. Jangan melewati share yang gagal dan langsung melakukan switch global.

| Langkah | Gate masuk | Aksi yang direncanakan dan bukti lulus | Jangan lakukan |
|---|---|---|---|
| B1. Inventaris dan baseline klien | Owner dan pemakai share menyetujui daftar share dan klien uji. | Untuk setiap share, catat nama, path kanonis/identitas mount, root RAST yang disetujui, UID/GID dan ACL efektif, mode RO/RW, browseable, guest, kelompok/pengguna yang boleh/ditolak, serta hasil akses CasaOS dari klien. Cadangkan konfigurasi Samba dan state RAST yang relevan secara root-only, dengan hash, mode, pemilik, serta catatan `smb.rast.conf` ada/tidak. | Jangan salin kredensial, perluas ekspor, ubah filesystem/ACL/password atau gunakan path symlink/protected untuk mengejar kompatibilitas. |
| B2. Stage satu share | Path dipetakan ke root RAST yang disetujui, tidak overlap secara berbahaya, dan ACL efektif dapat dipertahankan. | Impor satu share dengan `enabled=false`, `guestOk=false` secara default dan kebijakan eksplisit. Catat ID baris, hasil pemetaan, kebijakan dan baseline config. Uji salinan yang diaktifkan di Samba staging terisolasi bersama konfigurasi utama kandidat; `testparm` harus lulus dan definisi efektif harus cocok. Uji klien sesuai B4 dan latih rollback sebelum share berikutnya. | Jangan ubah include live untuk tiap share, aktifkan guest demi meloloskan uji, atau aktifkan dua definisi dengan nama sama. Share yang tidak kompatibel tetap memblokir switch sampai ada solusi yang disetujui. |
| B3. Switch include satu kali | Keenam share atau pengganti yang disetujui sudah lulus staging, klien siap, tidak ada pekerjaan tulis aktif, rollback diuji, dan perubahan live disetujui terpisah. | Render `smb.rast.conf` dari share RAST yang diaktifkan; helper mengelola file itu saja. Saat `includeMode=casaos`, verifikasi hasil render belum mengganti ekspor aktif. Validasi konfigurasi lengkap kandidat, lalu operator mengganti include aktif secara atomik dari `smb.casa.conf` ke `smb.rast.conf` di `smb.conf` dan reload Samba. Catat hash sebelum/sesudah, `includeMode=rast`, `testparm`, state layanan dan definisi efektif. Biarkan `smb.casa.conf` utuh sebagai sumber rollback dan pantau apakah CasaOS menulis ulang include. | Jangan gunakan `includeMode=both` untuk nama yang sama. Jangan ubah file sumber CasaOS, restart host, atau stop/disable CasaOS. Bila dua pengelola tidak dapat berdampingan tanpa menulis ulang include, rollback, bukan memaksa. |
| B4. Verifikasi per share dari klien | Setelah B2 pada staging, lalu ulangi pada live segera setelah B3. | Putuskan koneksi SMB uji lama dan lakukan reconnect ke nama share yang sama dari klien yang biasa dipakai, dengan akun berizin dan akun yang harus ditolak. Catat hasil listing/baca, penolakan akses tak sah/guest sesuai kebijakan, dan penolakan tulis untuk share RO. Untuk RW, uji create/read/rename/delete hanya dengan berkas dummy pada direktori scratch yang disetujui di luar `/DATA`; bila target live tidak memiliki lokasi scratch aman, uji tulis di staging dan catat bahwa validasi tulis live belum dilakukan. Verifikasi ulang keenam share, layanan lain, serta mode include setelah window observasi yang disetujui. | Jangan gunakan berkas pengguna sebagai fixture, melemahkan ACL, mencatat password, atau menganggap `testparm` dan sesi klien yang masih cache sebagai bukti akses. |

**Rollback Samba:** bila satu share gagal di staging, nonaktifkan/lepas hanya baris staging yang baru dibuat dan verifikasi ekspor CasaOS masih utuh. Bila reload, include, ACL, akses klien, atau mount salah setelah switch live, hentikan aktivasi dan pulihkan `smb.conf` dari salinan baseline secara atomik; validasi `testparm`, reload Samba dan pastikan `includeMode=casaos`. Uji reconnect enam share dengan klien, pastikan `smb.casa.conf` tetap cocok dengan hash awal, lalu pulihkan hanya state share RAST dan file hasil render yang berubah (termasuk keadaan tidak ada bila itulah baseline). Catat waktu, hasil uji klien dan hash akhir. Jangan hapus folder share atau memulihkan seluruh DB untuk rollback Samba.

**Gate keluar:** jangan membuka 7.A hanya karena impor tercatat atau konfigurasi Samba valid. Bukti yang diperlukan adalah lifecycle dan boot per app yang dibutuhkan, semua share yang diperlukan lolos uji akses klien, dan rollback kedua jalur terbukti. Jika `apps-handed-over` masih merah, termasuk karena entri registration-only, catat sebagai blocker. `explicit-confirmation=false` adalah gate penghapusan, bukan alasan untuk mencoba POST removal. Pada tugas dokumentasi ini tidak ada login live, impor/adopsi/handover, perubahan Samba/`fstab`, restart/reboot, perubahan container atau `/DATA`.

## Phase 6 Tahap 2: deployment live pada 6 Desember 2026

**PASS.** RAST `b9cba85` berjalan di live sejak 05:04 WIB. Endpoint `removal-readiness` mengembalikan HTTP `200` dengan `backup-verified=true` dan `rollback-available=true` berdasarkan bukti Phase 6 di disk. Verdict keseluruhan tetap `ready=false`; Phase 7 tidak dimulai.

Bukti deployment: `/var/backups/rast-phase6-deploy-20261206T050445+0700/` (`root`, mode `0700`). Build `cargo build --release --locked -j 1` lulus. Biner kandidat dan biner live memiliki SHA-256 `3867f2fc5a8bc4e74e29c7cc5f5d8e4021724435b606e83c25f33404fb7962c5` dan ukuran `21.861.496` byte.

| Pemeriksaan | Hasil |
|---|---|
| Baseline dan quiescence | Skema `42`, `7` dari `10` container berjalan, `0` koneksi RAST established, dan `0` error fatal CasaOS. Quiescence diperiksa kembali sebelum menghentikan web. |
| Cadangan sebelum swap | `rast.previous`, salinan DB konsisten `rast.db` yang diambil ulang saat web berhenti (`0600`), dan salinan konfigurasi `rast.toml` (`0600`). Profil `--phase6` mencatat keadaan awal drop-in untuk rollback. |
| Konfigurasi backup | Web dan helper menggunakan `/mnt/hdd2_HDD-1/backups/rast` (`rast:rast`, `0700`, `/dev/sdb1`) melalui drop-in systemd. `/DATA` tetap di `/dev/sda2`. Eksklusi 4 soket dan 4 symlink dikonfigurasi eksplisit; direktori bukti Phase 6 tetap terpisah dan hanya dibaca helper. |
| Readiness layanan | `rast.service`, `rast-worker.service`, dan `rast-storage-helper.service` aktif setelah swap/restart dan polling readiness. PID baru berturut-turut `553350`, `553460`, `553517`. Status enablement dipertahankan, termasuk worker yang tetap `disabled` untuk boot. |
| HTTP dan skema | `/healthz` `200`, login baru `200`, coexistence `200` dengan `dockerAvailable=true` sebelum dan sesudah restart worker/helper. Skema `42` tetap, `quick_check=ok`. |
| Recovery | `removal-readiness.json`: `backup-verified=true`, `rollback-available=true`, `ready=false`. Verifikator memeriksa arsip, manifest, checksum, laporan restore staging dan bukti rollback yang sudah ada; tidak menjalankan backup atau restore baru ke `/DATA` live. |
| H5 | `anaconda3`, `prowlarr`, `gopeed`, dan `multica` `200`; `alist` dan `big-bear-dockhand` tetap `400` sesuai kebijakan. |
| Shortcut | Tepat dua entri baseline tetap ada: Alist `:5244` dan Dockhand `:3003`. Tidak mendaftarkan shortcut ulang. |
| Preservasi H6 | **17/17 lulus**, termasuk lifecycle container, layanan lain, mountinfo host identik, mountinfo web setelah normalisasi sandbox, konfigurasi tetap, dan hash executable ketiga proses RAST cocok dengan kandidat. |

Verifikasi selesai pukul **05:05:17 WIB**. Tidak diperlukan rollback deployment. Biner dan konfigurasi CasaOS, `/DATA` live, container Docker, Samba, dan `/etc/fstab` tidak diubah. Tidak ada global prune atau POST adopt/import/handover.

## Phase 6 Tahap 1: aktivasi scope data dan gate readiness (6 Desember 2026)

**Gate lokal Tahap 1 lulus.** Implementasi awal di `4158aec` mengaktifkan scope `data`, menambahkan `Config::backup_dir`, menghubungkan gate ke bukti disk melalui `RecoveryEvidence`, dan menyediakan profil harness `--phase6`. Perbaikan lanjutan menyesuaikan pembacaan manifest rollback: direktori mencatat ukuran inode dan tidak memiliki `sha256`, sedangkan entri tar direktori berukuran nol. Hash tetap wajib untuk berkas reguler. Replay offline terhadap bukti Phase 6 nyata lulus untuk kedua gate; bukti yang tidak dikonfigurasi menghasilkan `false` untuk keduanya.

### Keputusan konfigurasi `RAST_BACKUP_DIR` dan scope `data`

1. **`RAST_BACKUP_DIR` dipindahkan ke disk terpisah `/mnt/hdd2_HDD-1/backups/rast` (`/dev/sdb1`)**: `src/host_storage/daemon.rs` (`create_data_archive_with_excludes`) menolak menulis arsip `/DATA` ke filesystem yang sama dengan `/DATA` (`/dev/sda2`). `Config::backup_dir` (`src/config.rs`) kini menerima override `RAST_BACKUP_DIR` atau `backup_dir` pada `rast.toml`, dan `src/host_storage/unit.rs` menambahkan `RequiresMountsFor=` pada unit `rast-storage-helper.service`. Saat deploy Phase 6, direktori `/mnt/hdd2_HDD-1/backups/rast` (`0700`, milik `rast:rast`) dan drop-in systemd (`rast.service.d/phase6-backup.conf` dan `rast-storage-helper.service.d/phase6-backup.conf`) disiapkan untuk menyelaraskan `RAST_BACKUP_DIR`, `ReadWritePaths`, `RAST_RECOVERY_EVIDENCE_DIR=/mnt/hdd2_HDD-1/backups/rast-phase6-20261206`, serta `RAST_BACKUP_DATA_EXCLUDES` berisi 8 entri relatif `AppData/...` (4 soket UNIX dan 4 symlink yang teridentifikasi pada baseline Phase 6).
2. **Scope `data` (`src/backup/mod.rs` & `frontend/src/apps/backup/index.ts`)**: `SCOPES` diperluas menjadi `["db", "config", "users", "apps", "system", "data"]`. `import_data_archive`, `verify`, dan `test_restore` memvalidasi `manifest-data.json` dan melaporkan `excludes` secara eksplisit (tidak ada skip diam-diam), sementara `restore_system_snapshot` dan `validate_outer_restore_archive` menolak restore langsung ke `/DATA` live tanpa `staging_root`.
3. **Gate `backup-verified` dan `rollback-available` (`src/host_storage/casaos.rs`, `src/host_storage/recovery_evidence.rs`)**: `removal_readiness` memanggil `Request::RecoveryEvidence` pada `rast-storage-helper` (peer root terautentikasi). Verifikator menghitung ulang SHA-256 sidecar, memvalidasi `data-pre-manifest.json`, `data-full-20261206.tar.gz` (termasuk rekonstruksi SHA-256 entri sparse GNU PAX 1.0 tanpa ekstraksi), `data-verify-restore.json`, `casaos-pre-manifest.json`, `casaos-rollback-20261206.tar.gz`, `casaos-rollback-verify.json`, serta SHA-256 `/usr/bin/casaos` dan `/usr/bin/casaos.v0.4.15-orig` di disk. Bila `RAST_RECOVERY_EVIDENCE_DIR` kosong atau salah satu pemeriksaan gagal, gate tetap `false`.

### Hasil verifikasi lokal sebelum Tahap 2

| Pemeriksaan | Hasil | Detail terverifikasi |
|---|---|---|
| Frontend (`npm --prefix frontend run typecheck`, `test -- --run`, `build`) | **Lulus** | `158` pass, `0` fail; `vite build` selesai dalam `3,36 dtk`. |
| Harness deploy (`scripts/test-deploy-live-harness.py` & `dry-run`) | **Lulus** | `14` unit test Python lulus (`0,010 dtk`); `dry-run` `PASS` (`10` subcheck). |
| Offline root replay (`examples/verify-recovery-evidence.rs`) | **Lulus** | Dengan `RAST_RECOVERY_EVIDENCE_DIR=/mnt/hdd2_HDD-1/backups/rast-phase6-20261206`: `{"backup_verified":true,"rollback_available":true,"detail":"Backup and rollback evidence verified."}` (exit `0`). Tanpa env tersebut: `{"backup_verified":false,"rollback_available":false,"detail":"Recovery evidence could not be verified."}` (`exit 1`). |
| `cargo test --locked -j 1` | **Lulus** | Uji ulang `834 passed, 5 ignored (9 suites, 534.49s)`. |
| `cargo clippy --all-targets --locked -j 1 -- -D warnings` | **Lulus** | Uji ulang: `cargo clippy: No issues found`. |

Clippy awal gagal (`exit 101`) dengan `error: variable does not need to be mutable` (`-D unused-mut`) pada `let mut required_files` di `src/host_storage/recovery_evidence.rs:1253`. Deployment ditahan saat itu. Deklarasi fixture diperbaiki tanpa mengubah logika verifier, lalu Clippy dan suite Rust dijalankan ulang serial dan lulus. Pada penutupan Tahap 1, host live masih menjalankan `2a0e8e3` tanpa perubahan.

## Phase 6: backup /DATA dan verifikasi rollback CasaOS pada 6 Desember 2026

**Backup penuh `/DATA` ke disk terpisah `/mnt/hdd2_HDD-1` (`539.548.289` byte, `21.791` entri), verifikasi restore pada direktori staging terisolasi (`0` mismatch, `0` live drift), serta verifikasi integritas dan rehearsal rollback biner/konfigurasi CasaOS lulus.** Seluruh layanan RAST, CasaOS, Docker, Samba, `/DATA`, dan `/etc/fstab` tetap utuh tanpa mutasi. Pada tingkat kode dan konfigurasi RAST yang berjalan di live host (`2a0e8e3`), scope `data` serta gate `backup-verified` dan `rollback-available` pada `GET /api/admin/storage/casaos/removal-readiness` masih tertutup (`false`) hingga perubahan kode/konfigurasi Phase 6 diotorisasi untuk deployment.

### Baseline segar dan pemetaan `/DATA`

Seluruh artefak bukti Phase 6 disimpan di `/mnt/hdd2_HDD-1/backups/rast-phase6-20261206/` (mode `0700`, milik `root:root`). Tidak ada kredensial, cookie, token, body login, maupun nilai environment aplikasi yang dicatat ke artefak atau repositori.

| Komponen baseline | Hasil terverifikasi (`baseline.json`, **02:15:31 WIB**) |
|---|---|
| Pemisahan disk | `/DATA` dan `/var/lib/rast/backups` berada pada `/dev/sda2` (`ext4`, `st_dev=2050`, `26.751.180.800` byte tersedia). `/mnt/hdd2_HDD-1` berada pada `/dev/sdb1` (`ext4`, `st_dev=2065`, `87.641.366.528` byte tersedia). |
| Layanan RAST (4 unit) | `rast.service` (`active/running`, PID `299835`, `enabled`), `rast-worker.service` (`active/running`, PID `301907`, `disabled`), `rast-storage-helper.service` (`active/running`, PID `301948`, `enabled`), `rast-terminal.service` (`active/running`, PID `793`, `enabled`). |
| Layanan CasaOS (6 unit) | `casaos.service` (PID `1331`), `casaos-app-management` (PID `4288`), `casaos-local-storage` (PID `1598`), `casaos-gateway` (PID `1150`), `casaos-message-bus` (PID `1261`), `casaos-user-service` (PID `1364`), seluruhnya `active/running` dan `enabled`. |
| Layanan infrastruktur (3 unit) | `docker.service` (PID `2842`), `smbd.service` (PID `1438`), `nmbd.service` (PID `1415`), seluruhnya `active/running` dan `enabled`. |
| Container Docker (10 total) | `7` running sejak `2026-12-05T14:09:03Z` (`restarts=0`): `alist`, `cloudflared`, `dockhand`, `earnapp`, `honeygain-1`, `honeygain-pot`, `webdav`. `3` exited tetap: `earnapp1`, `hgi-manager`, `omniroute_old-omniroute_old-1`. |
| RAST DB & mountinfo | Skema `v42`; `backups=0`, `managed_mounts=0`, `casaos_app_imports=0`, `casa_app_instances=0`, `app_shortcuts=2` (`Alist`, `Dockhand`). `/proc/1/mountinfo` `54` baris; `/proc/299835/mountinfo` `72` baris. |
| Inventaris `/DATA` | `21.795` inode total (`5.274` direktori, `16.513` berkas reguler sebesar `1.538.046.394` byte / ~`1,43 GiB`, `4` symlink, `4` soket UNIX runtime, `0` error scan). |

Rincian direktori di bawah `/DATA`:

| Direktori | Berkas reguler | Direktori | Symlink | Soket dieksklusi | Ukuran reguler (byte) |
|---|---|---|---|---|---|
| `/DATA/AppData` (`20` app) | `16.513` | `5.265` | `4` | `4` | `1.538.046.394` |
| `/DATA/Documents` | `0` | `0` | `0` | `0` | `0` |
| `/DATA/Downloads` | `0` | `0` | `0` | `0` | `0` |
| `/DATA/Gallery` | `0` | `0` | `0` | `0` | `0` |
| `/DATA/Media` (`Movies`, `TV Shows`, `Music`) | `0` | `3` | `0` | `0` | `0` |

Empat soket UNIX runtime (`DATA/AppData/obsidian/config/.XDG/.obsidian-cli.sock`, `DATA/AppData/obsidian/config/.XDG/wayland-1`, `DATA/AppData/pycharm/config/.XDG/wayland-0`, `DATA/AppData/pycharm/config/.XDG/wayland-1`) dicatat sebagai `excluded_sockets` karena `tar` tidak dapat mengarsipkan berkas soket. Empat symlink (`big-bear-seerr/config/logs/{.machinelogs.json,seerr.log}` dan `obsidian/config/.XDG/selkies-cups/bin/{daemon,filter}`) diarsipkan sebagai symlink beserta targetnya.

### Backup penuh `/DATA` dan verifikasi restore di staging

Backup dijalankan secara online sementara 7 container tetap berjalan (salinan level-berkas, bukan snapshot blok atomik) ke disk sekunder `/mnt/hdd2_HDD-1`:

| Tahap | Artefak & hasil terverifikasi |
|---|---|
| Manifest pra-backup | `data-pre-manifest.json` (SHA-256 manifest di `data-pre-manifest.sha256`): `16.513` hash SHA-256 berkas reguler, `5.274` direktori, `4` symlink, `4` soket dieksklusi, `0` error. |
| Pembuatan arsip | `data-full-20261206.tar.gz` (`tar --format=pax --acls --xattrs --numeric-owner --sparse --no-recursion`): `539.548.289` byte, `21.791` entri, selesai dalam `29,601` detik, exit code `0`, `stderr` kosong. |
| Hash arsip | `data-full-20261206.tar.gz.sha256`: `9469d5ae8cffa1c1418c5f4d3990498dee87524d5f2cfa62b373dffb0f2c13f1`. |
| Ekstraksi staging | Diekstrak ke `/mnt/hdd2_HDD-1/backups/rast-phase6-20261206/staging-restore-data/` (bukan `/DATA` live) dalam `54,723` detik, exit code `0`, lalu direktori staging dibersihkan (`staging_dir_cleaned=true`). |
| Verifikasi integritas restore | `data-verify-restore.json` (`02:18:49 WIB`): `archive_sha256_matched=true`, `0` direktori hilang/ekstra/mismatch metadata, `0` berkas reguler hilang/ekstra/mismatch (ukuran, mode, UID/GID, dan SHA-256 seluruh `16.513` berkas cocok 100%), `0` symlink mismatch (`4/4` target cocok). |
| Pemeriksaan drift live | Pemindaian ulang `/DATA` live setelah verifikasi mencatat `0` `live_drift_files`, `0` path baru, dan `0` path terhapus. |

### Verifikasi kesiapan rollback CasaOS

Verifikasi rollback dilakukan secara non-destruktif tanpa mengganti biner atau konfigurasi CasaOS live:

| Pemeriksaan rollback | Hasil terverifikasi (`casaos-rollback-verify.json`, **02:18:56 WIB**) |
|---|---|
| Biner CasaOS live (`/usr/bin/casaos`) | `23.986.336` byte, SHA-256 `6c17cd33f721b193cb740eae2e51b66d7eeb4aa6a42eae70707c80f6bedfc0dc`, cocok dengan `/proc/1331/exe` pada `before.json` deployment `2a0e8e3`. |
| Biner backup upstream (`/usr/bin/casaos.v0.4.15-orig`) | `6.846.944` byte, SHA-256 `f7e39c308e3cc5c226c31b8971a8542007e577e45360514f87e7153f85a081da` (utuh sejak `2026-06-16`), eksekusi `-v` mengembalikan `v0.4.15`. |
| Paket snapshot rollback (`casaos-rollback-20261206.tar.gz`) | `79.668.475` byte, SHA-256 `f73ef064c41d1adbfcf3ded9f141ca9ae27f0bb5512e3bc0ec8978e24026fafb`, `3.330` entri (`2.254` berkas reguler): seluruh `/usr/bin/casaos*`, `/etc/casaos`, `/var/lib/casaos`, `/etc/samba/smb.casa.conf`, `/etc/samba/smb.conf`, dan unit `/usr/lib/systemd/system/casaos*.service*`. |
| Rehearsal restore & swap biner di staging | Ekstraksi ke `staging-restore-casaos/` menunjukkan `0` mismatch dari `3.330` entri; salinan `casaos.v0.4.15-orig` ke `casaos.rollback-rehearsal` menghasilkan SHA-256 `f7e39c308e3cc5c226c31b8971a8542007e577e45360514f87e7153f85a081da` dan `-v` = `v0.4.15`, lalu direktori staging dibersihkan. |

Prosedur rollback CasaOS terverifikasi untuk jendela pemeliharaan:
1. Jika hanya mengembalikan biner upstream `v0.4.15`: hentikan `casaos.service` (dan layanan CasaOS dependen bila perlu), salin `/usr/bin/casaos` yang berjalan ke path backup sementara, salin `/usr/bin/casaos.v0.4.15-orig` ke `/usr/bin/casaos` (verifikasi SHA-256 `f7e39c308e3cc5c226c31b8971a8542007e7153f85a081da`), jalankan kembali `casaos.service`, dan verifikasi status systemd serta UI CasaOS.
2. Jika mengembalikan state CasaOS, Samba, atau `/DATA` secara penuh: verifikasi `.sha256` arsip di `/mnt/hdd2_HDD-1/backups/rast-phase6-20261206/`, hentikan container/layanan terkait, ekstrak terlebih dahulu ke direktori staging sementara untuk pemeriksaan, lalu pulihkan `/etc/casaos`, `/var/lib/casaos`, `/etc/samba/smb*.conf`, atau `/DATA` menggunakan `tar --numeric-owner --preserve-permissions --same-owner`, kemudian jalankan `systemctl daemon-reload`, nyalakan layanan, dan validasi terhadap `data-pre-manifest.json` dan `casaos-pre-manifest.json`.

### Status gate Phase 6 dan pemeriksaan pasca-uji

`after-check.json` (**02:18:56 WIB**) mengonfirmasi `services_unchanged=true`, `containers_unchanged=true`, `mountinfo_unchanged=true`, dan `GET /healthz` mengembalikan `200 ok`. Ruang tersisa pada `/mnt/hdd2_HDD-1` setelah penyimpanan kedua arsip dan manifest adalah `82G` (`83%` terpakai).

| Gate / kriteria Phase 6 (`PLAN.md`) | Status saat ini | Keterangan terverifikasi |
|---|---|---|
| Backup penuh `/DATA` di disk terpisah & verifikasi restore staging | **Lulus (operasional)** | `data-full-20261206.tar.gz` di `/mnt/hdd2_HDD-1` (`/dev/sdb1`) lolos verifikasi SHA-256 dan restore staging `16.513/16.513` berkas (`0` mismatch, `0` drift). |
| Integritas `casaos.v0.4.15-orig`, snapshot rollback CasaOS, & rehearsal non-destruktif | **Lulus (operasional)** | SHA-256 biner asli & ter-patch cocok; `casaos-rollback-20261206.tar.gz` lolos verifikasi `3.330` entri dan rehearsal copy `-v` `v0.4.15`. |
| Scope `"data"` pada `src/backup/mod.rs` (`SCOPES`) | **Belum aktif** | `SCOPES` masih `["db", "config", "users", "apps", "system"]`; `rast-storage-helper` masih mengarah ke `RAST_BACKUP_DIR=/var/lib/rast/backups` (`/dev/sda2`, satu filesystem dengan `/DATA`) dan `/DATA` memiliki `4` soket UNIX + `4` symlink yang belum dikonfigurasi di `backup_data_excludes`. |
| Gate `backup-verified` & `rollback-available` pada `GET /api/admin/storage/casaos/removal-readiness` | **Tertutup (`false`)** | `casaos::removal_readiness` (`src/host_storage/casaos.rs`) masih meneruskan `backup_verified=false`, dan `evaluate_removal_gates` masih menetapkan `rollback-available=false`. Phase 7 (cutover/pelepasan CasaOS) belum dimulai. |

## Deployment live dan verifikasi H5/shortcut pada 6 Desember 2026

**Build `dev-rastplus` pada `2a0e8e3ac4345cde65a8eea31083461754883610` berhasil
di-deploy ke host live dengan 24/24 sub-check dan 16/16 pemeriksaan akhir H6
lulus.** Seluruh layanan RAST menjalankan biner baru, skema database naik ke
**v42** dengan tabel `app_shortcuts`, gate H5 `anaconda3` berbalik dari `400` ke
**HTTP 200**, dan shortcut WebUI untuk `alist` serta `dockhand` terdaftar dan
terverifikasi merespons. Hasil ini memvalidasi binary deployment dan API
read-only/shortcut; Phase 6 dan Phase 7 belum dimulai dan ini bukan izin
cutover.

### Baseline, build, backup, dan penggantian biner

Seluruh bukti berada di `/var/backups/rast-deploy-20261206T014900+0700/` (mode
`0700`, milik `root:root`). Tidak ada password, cookie, token CSRF, body login,
Compose mentah, atau nilai environment app yang ditulis ke repo maupun file
bukti.

| Tahap | Hasil dan sumber bukti lokal |
|---|---|
| Baseline fresh & quiescence | `before.json`, **01:55:58 WIB**: `0` koneksi established ke `:8720`, skema **v41**, `10` container total (`7` running), CasaOS PID **1331** (`NRestarts=0`, `0` marker fatal), web PID **248405**, worker PID **248403**, helper PID **248404**, biner live SHA-256 `f6564494a86f72c8db42b77bef9349a276a9e0d7a85ccb9e3c46d6db369a689d`. |
| Build release serial | VM staging mati (tidak ada proses QEMU). `npm --prefix frontend run build` lolos dalam **3,42s**; `cargo build --release --locked -j 1` lolos dalam **3m 53s**. Biner baru berukuran **21.711.768 byte**, SHA-256 `711b75ba5a69504cf43f2a413d4b4dabb3401a0c7c2396bf24635ff393c600a5`. Sumber: `build.json`. |
| Replay offline | Probe ditautkan dengan `-C panic=abort` ke `target/release/librast.rlib`. `prepare_adoption` meluluskan `anaconda3`, `prowlarr`, `gopeed`, dan `multica`, serta menolak `alist` dan `big-bear-dockhand` (`approve_overrides=true`). Sumber: `rast-deploy-20261206-r2-replay.log`. |
| Backup pra-penggantian | Biner lama disalin ke `/usr/local/bin/rast.4905e55-backup-20261206-r2` (backup `/usr/local/bin/rast.v0.11.0-orig` tetap utuh). `/etc/rast/rast.toml` dan `/var/lib/rast/rast.db` (via SQLite backup API, lalu diperbarui setelah web berhenti) disimpan dalam `rast.toml` dan `rast.db` (`backup.json`). |
| Penggantian & migrasi web | Stop/start `rast.service` pada **01:56:12-01:56:13 WIB** (`deployment.json`). PID baru **299835**, `/healthz` **HTTP 200** pada percobaan ke-2 (**254,16 ms**), hash `/proc/299835/exe` cocok dengan kandidat, skema naik **v41 -> v42**, tabel `app_shortcuts` tercipta, `PRAGMA quick_check=ok`. |

### Restart terpisah, handshake, H5 live, dan app shortcuts

| Gate | Hasil terverifikasi |
|---|---|
| Login & koeksistensi awal | Login fresh **HTTP 200** (hanya di memori); `GET /api/admin/storage/casaos` **HTTP 200**, `dockerAvailable=true`, `dockerReason="docker worker is reachable"`, `detected=true`, `appdataReadable=true` (`coexistence-initial.json`). |
| Restart `rast-worker.service` | PID **248403 -> 301907**, aktif dalam **2** polling (**172,28 ms** setelah artefak transien hash exe pada polling ke-1), `op=version` atas nama `rast` **ok=true** (`protocolVersion=1`, `rastVersion=0.11.0`, Docker `29.10.1`). Sumber: `worker-restart.json`. |
| Restart `rast-storage-helper.service` | PID **248404 -> 301948**, aktif dalam **2** polling (**173,59 ms**). `rast storage status` sebagai `root` **exit 0** (`on`) dan sebagai `rast` **exit 0** (`on`); caller `nobody` ditolak **exit 3** (`off`). Sumber: `helper-restart.json`. |
| Koeksistensi pasca-restart | `GET /api/admin/storage/casaos` tetap **HTTP 200** dengan `dockerAvailable=true` (`coexistence-after-restarts.json`). |
| H5 live (`GET /api/admin/storage/casaos/apps/{app}`) | `anaconda3` **HTTP 200** (1 service, `/var/lib/casaos/apps/anaconda3/docker-compose.yml`); `prowlarr` **HTTP 200** (1 service); `gopeed` **HTTP 200** (1 service); `multica` **HTTP 200** (3 service); `alist` **HTTP 400** (ditolak sesuai desain); `big-bear-dockhand` **HTTP 400** (ditolak sesuai desain). Sumber: `h5-live-results.json`. |
| Penemuan port & verifikasi URL | `docker inspect` membaca publikasi live `alist` `5244/tcp -> 5244` dan `dockhand` `3000/tcp -> 3003` (`shortcut-port-evidence.json`). `GET http://192.168.100.40:5244/` mengembalikan **HTTP 200** (`text/html`, **3.905** byte); `GET http://192.168.100.40:3003/` mengembalikan **HTTP 200** (`text/html`, **940** byte). Sumber: `url-alist.json`, `url-dockhand.json`. |
| Registrasi & daftar shortcut | `POST /api/admin/app-shortcuts` mendaftarkan `Alist` (`containerRef=alist`, `http://192.168.100.40:5244/`) dan `Dockhand` (`containerRef=dockhand`, `http://192.168.100.40:3003/`); `GET /api/admin/app-shortcuts` mengembalikan **2** item sesuai payload (`shortcuts.json`). |

### Perbandingan akhir gaya H6

`h6-comparison.json` mencatat **16/16** pemeriksaan lulus penuh (`passed=true`):

- **Layanan & stabilitas:** `rast.service` PID **299835**, `rast-worker.service`
  PID **301907**, `rast-storage-helper.service` PID **301948**, ketiganya
  `active` dengan `NRestarts=0` dan executable process cocok dengan SHA-256
  kandidat. `UnitFileState` seluruh layanan terjaga (`rast-worker.service` tetap
  `disabled` saat boot). Seluruh layanan non-RAST identik, termasuk `casaos.service`
  PID **1331**, `NRestarts=0`, dan **0** marker fatal pada journal CasaOS.
- **Container & data:** **10** container total (**7** running) tetap memiliki
  ID, state, `StartedAt`, `RestartCount`, port, mount, dan label Compose yang
  identik. Seluruh hash file konfigurasi, Compose, fstab, Samba, unit, dan
  backup asal tidak berubah kecuali `/usr/local/bin/rast`.
- **Database & quiescence:** seluruh tabel non-shortcut identik,
  `app_shortcuts` berisi **2** baris, migrasi berakhir pada **v42**, dan `0`
  koneksi established ke `:8720`.
- **Mountinfo:** `/proc/1/mountinfo` identik byte-for-byte. Namespace web tetap
  **72** entri dengan hanya **2** artefak `PrivateTmp=yes` yang terizinkan
  (`/tmp` dan `/var/tmp` direkreasikan) dan **0** pelanggaran.

Tidak ada perubahan biner/config CasaOS, `/DATA`, container Docker, Samba, atau
fstab. Tidak ada prune maupun `POST` adopt, import, atau handover.

## Perbaikan harness deployment dan investigasi namespace web (6 Desember 2026)

**Penyebab kegagalan `restart-worker-helper` terlacak ke balapan kesiapan
`Type=simple` tanpa polling dan assertion yang menelan traceback, sedangkan
perbedaan mountinfo web `74 -> 72` terbukti merupakan artefak boot-vs-restart
systemd, bukan regresi mount host.** Harness deployment dipindahkan ke
[`scripts/deploy-live-harness.py`](../scripts/deploy-live-harness.py) dengan
suite unit test offline
[`scripts/test-deploy-live-harness.py`](../scripts/test-deploy-live-harness.py).
Seluruh bukti di bagian ini berasal dari inspeksi read-only dan uji offline;
tidak ada layanan live yang disentuh pada tahap perbaikan ini.

### Diagnosis `restart-worker-helper`

Journal presisi milidetik (`00:57:38-00:57:40`) menunjukkan kandidat
`rast-worker.service` (PID **248362**) dan `rast-storage-helper.service` (PID
**248367**) sama-sama start normal dan mencapai log `listening` tanpa error atau
penolakan sebelum rollback menghentikan keduanya. `rast-worker.service` start
pada `00:57:39.246` dan log `docker worker listening` pada `00:57:39.337966`
(**+91,8 ms**); `rast-storage-helper.service` start pada `00:57:39.283` dan log
`storage helper listening` pada `00:57:39.336854` (**+53,8 ms**), lalu rollback
mulai menghentikan keduanya pada `00:57:39.395` (**+58 ms** sesudahnya).

Kedua unit memakai `Type=simple` (`/etc/systemd/system/rast-worker.service`,
`/etc/systemd/system/rast-storage-helper.service`) dan baru memanggil
`UnixListener::bind`, `set_permissions(0o660)`, dan `chown` sesudah runtime
Tokio aktif (`src/worker/mod.rs:226-231`, `src/host_storage/daemon.rs:2106-2113`).
Sub-perintah `rast storage enable` sendiri memakai loop polling 30x100 ms untuk
menunggu socket siap (`src/host_storage/unit.rs:147-153`), sedangkan
`rast storage status` keluar dengan kode **3** (`storage helper: off`) ketika
socket belum tersambung (`src/main.rs:621-631`). Harness lama me-restart kedua
unit berurutan tanpa polling kesiapan lalu langsung meng-assert `exit == 0` pada
`rast storage status`, dan blok `except` hanya menyimpan nama kelas
`AssertionError` tanpa `traceback` maupun status sub-check.

### Investigasi perbedaan mountinfo web (`74 -> 72`)

Perbandingan snapshot `before.json` (web PID **1373**) terhadap
`final-rollback.json` (web PID **248405**) bersama log boot (`journalctl -b`)
membuktikan tiga fakta:

1. **Mount host tidak berubah.** `/proc/1/mountinfo` sebelum dan sesudah
   restart identik byte-for-byte (**54** entri), termasuk tetap adanya
   `/run/user/112` dan `/run/user/112/doc` di host.
2. **Perbedaan disebabkan urutan boot vs restart sandbox systemd.** Saat boot,
   `rast.service` (`After=network-online.target`) masuk ke mount namespace pada
   **21:08:51**, sebelum sesi `lightdm` UID **112** dibuka pada **21:08:54**,
   sebelum `docker.service` start pada **21:08:59**, dan sebelum mount tambahan
   di `/mnt/` selesai terpasang. Karena `PrivateMounts=no`, mount host yang
   muncul sesudah **21:08:51** terpropagasi ke PID **1373** dengan flag `rw`.
   Ketika `rast.service` di-restart saat host sudah penuh, unit kembali
   menerapkan `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp=yes`, dan
   `PrivateDevices=yes` (`deploy/rast.service:50-54`) pada seluruh mount yang
   sudah ada.
3. **Seluruh 21 perbedaan terklasifikasi sebagai artefak sandbox systemd:**
   - **2 mount sesi non-RAST hilang (`74 -> 72`):** `/run/user/112` (`tmpfs`)
     dan `/run/user/112/doc` (`fuse.portal`) milik `lightdm` (UID **112**,
     berbeda dari `rast` UID **996**), sementara `/run/user` pada web tetap
     ter-mask ke `/systemd/inaccessible/dir` oleh `ProtectHome=yes` dan entri
     aslinya tetap ada pada `/proc/1/mountinfo`.
   - **16 mount non-writable mengalami tightening flag:** `/mnt/hdd2_HDD-1`,
     satu mount cloud FUSE, 7 overlayfs container Docker, dan 7 namespace
     jaringan Docker berubah dari `rw` menjadi `ro,nosuid` atau mendapat
     `nosuid`, dengan `maj_min`, `root`, `fs_type`, `mount_source`,
     `super_options`, dan mode propagasi tetap identik. Jalur writable
     `ReadWritePaths=/var/lib/rast /srv/rast` tetap `rw,nosuid,relatime`.
   - **3 instance sandbox privat dibuat ulang:** `/dev` mendapat instance
     `tmpfs` baru (`PrivateDevices=yes`, `0:54 -> 0:61`), serta `/tmp` dan
     `/var/tmp` mendapat direktori root baru (`PrivateTmp=yes`). Mount bertumpuk
     `/proc/sys/fs/binfmt_misc` (2 entri) tetap terjaga.

Normalisasi pada `scripts/deploy-live-harness.py` tetap mewajibkan
`/proc/1/mountinfo` identik mentah, menjaga urutan mount bertumpuk, dan **gagal
tertutup (fail closed)** untuk perubahan backing (`maj_min`, `root`, `fs_type`,
`mount_source`, `super_options`), mode propagasi, tag opsional tak dikenal,
pelonggaran flag (`ro -> rw` atau hilangnya `nosuid`/`nodev`/`noexec`), mount
writable yang menjadi `ro`, penambahan mount baru, atau hilangnya mount di luar
daftar pengecualian `/run/user/<uid>(/doc)` milik non-RAST saat `ProtectHome=yes`
aktif.

### Perbaikan harness dan bukti uji offline

- **Pencatatan sub-check dan traceback lengkap:** `SubcheckRecorder` menulis
  `subchecks.json` setiap langkah dan `verification-failure.json` dengan
  `failed_subcheck`, `message`, dan `traceback` teredaksi (cookie/CSRF/password
  diganti `<REDACTED>`).
- **Polling kesiapan terikat batas waktu:** `wait_until` melakukan polling
  terbatas untuk status aktif systemd, perubahan `MainPID`, hash executable
  `/proc/<pid>/exe`, endpoint `/healthz`, socket worker (`op=version` sebagai
  `rast`), dan `rast storage status` sebagai `root` dan `rast` sebelum memeriksa
  penolakan `nobody`.
- **Pemisahan stage restart:** `restart-worker` (`worker-restart.json`) dan
  `restart-storage-helper` (`helper-restart.json`) dipisah menjadi dua tahap
  independen agar titik kegagalan selalu terlokalisasi.
- **Uji offline dan dry-run:** `python3 -I scripts/test-deploy-live-harness.py -v`
  lulus **8/8** test (`wait_until` retry/timeout, pemisahan stage dan redaksi
  traceback, normalisasi mountinfo positif, penolakan pelonggaran/writable `ro`,
  penolakan perubahan source/tag asing, penolakan hilangnya mount UID `rast`,
  dan CLI `dry-run`). Mode `dry-run` tanpa mutasi juga lulus terhadap fixture
  sintetis maupun pasangan snapshot nyata
  `/var/backups/rast-deploy-20261206T004500+0700/{before.json,final-rollback.json}`
  (**21** artefak valid, **0** pelanggaran).

## Percobaan deployment live dan rollback pada 6 Desember 2026

**Deployment tidak dipertahankan. Harness berhenti pada assertion gate restart
worker/helper, lalu memulihkan biner dan database lama.** Login dan report
koeksistensi kandidat sempat lolos, tetapi verifikasi H5 live serta pembuatan
shortcut tidak dijalankan. Tidak ada retry deployment setelah rollback.

### Baseline, build, dan backup

Seluruh waktu berikut memakai WIB. Bukti lokal berada di
`/var/backups/rast-deploy-20261206T004500+0700/`, milik `root:root`, mode `0700`.
JSON bukti memuat metadata pemeriksaan, bukan cookie, token CSRF, password,
body login, Compose mentah, atau nilai environment app. Snapshot DB dan salinan
konfigurasi yang diotorisasi tetap bersifat sensitif, mode `0600`; jangan
masukkan keduanya ke repo.

| Pemeriksaan | Hasil dan sumber bukti lokal |
|---|---|
| Sumber build | `dev-rastplus` pada `453db971255df7af4efad7742647990f484af6d9`; working tree bersih kecuali `.codegraph/`. Metadata tooling sementara dipindahkan ke `/tmp` sebelum build. Sumber: `build.json` dan pemeriksaan `git rev-parse HEAD`/`git status --porcelain=v1`. |
| Baseline fresh | `before.json`, **00:46:35**: CasaOS PID **1331**, web **1373**, worker **8206**, helper **32723**; semuanya `active/running`, `NRestarts=0`. Worker tetap disabled saat boot; helper enabled. **10 container total, 7 running**. |
| Quiescence | `ss -Htn state established '( sport = :8720 )'` kosong pada baseline, pemeriksaan sebelum swap, dan pemeriksaan akhir. Gate diulang tepat sebelum stop web. |
| Database awal | Skema **v41**. `casaos_app_imports`, `casa_app_instances`, `managed_mounts`, `storage_operations`, `shares`, `smb_shares`, dan `web_storage` kosong; `storage_usage=1`. Snapshot backup juga memuat katalog: **3** sources, **430** apps, **10** categories. Sumber: `before.json`, `rast.db`, `rollback-database-comparison.json`. |
| Build | VM staging mati, tidak ada proses QEMU. `npm --prefix frontend run build` lolos, termasuk typecheck; peringatan ukuran chunk Vite tetap ada. `cargo build --release --locked -j 1` lolos dalam **5m 04s**. Log frontend dan Cargo diarsipkan di direktori bukti. |
| Kandidat | Ukuran **21.711.704 byte**, SHA-256 `05f2f2742fa666f0f5363d5b9d25b9e604791aec85f9a3ad6f779da9836f45c2`. Sumber: `build.json`. |
| Replay offline | Probe ditautkan ke `target/release/librast.rlib` hasil build yang sama, dengan `-C panic=abort`. `prepare_adoption` terhadap sumber native asli meluluskan **anaconda3, prowlarr, gopeed, multica**; **alist** dan **big-bear-dockhand** tetap ditolak, termasuk dengan `approve_overrides=true`. Tidak memanggil helper/worker/API atau memutasi sumber native. Sumber: `rast-deploy-20261206-replay.rs` dan `.log`. |
| Pemeriksaan sebelum swap | `pre-swap.json`, **00:54:51**: layanan, container, migrasi/tabel yang disnapshot, hash, mountinfo, metadata direktori, dan identitas cocok dengan baseline. CasaOS tidak memiliki marker fatal. Sumber: `pre-swap-checks.json`. |
| Backup biner | `/usr/local/bin/rast.4905e55-backup-20261206`, SHA-256 `f6564494a86f72c8db42b77bef9349a276a9e0d7a85ccb9e3c46d6db369a689d`, cocok dengan biner live awal. `/usr/local/bin/rast.v0.11.0-orig` tidak ditimpa. |
| Backup DB/config | `rast.db` menggunakan SQLite backup API, mencakup state WAL. Snapshot diperbarui lagi setelah web berhenti, sebelum startup kandidat. `rast.toml` disalin dari `/etc/rast/rast.toml`. Hash serta UID/GID/mode DB asli dicatat dalam `backup.json`. |

Pemanggilan probe pertama gagal ditautkan karena panic strategy default
`unwind` tidak cocok dengan library release `abort`. Setelah parameter linker
probe disamakan, seluruh assertion replay lolos. Ini kesalahan kompilasi probe,
bukan kegagalan gate perilaku atau perubahan kode kandidat.

### Gate kandidat dan batas diagnosis

**Startup kandidat dan migrasi lolos; gate restart worker/helper tidak lolos.**
`deployment.json` mencatat stop/start web pada **00:55:31-00:55:32**, PID baru
**246627**, `/healthz` **HTTP 200**, dan SHA executable cocok dengan kandidat.
Migrasi **41 ke 42** berjalan; tabel `app_shortcuts` ada dan SQLite
`quick_check=ok`.

`http-summary.json` mencatat login fresh **HTTP 200** dan
`GET /api/admin/storage/casaos` **HTTP 200** sebelum restart worker/helper.
`coexistence-initial.json` mengonfirmasi `dockerAvailable=true`, worker reachable,
CasaOS terdeteksi, dan AppData readable. Kredensial, cookie, dan token CSRF hanya
dipakai di memori; body/header autentikasi tidak ditulis ke bukti.

Harness me-restart worker dan helper, lalu menangkap `AssertionError` pada
stage `restart-worker-helper`. `verification-failure.json` tidak merekam
sub-check maupun traceback assertion tersebut. `handshakes.json` belum tercipta,
sehingga hasil handshake kandidat **tidak dapat dinyatakan lolos**, dan penyebab
persis assertion **belum diketahui**.

Ringkasan journal menunjukkan worker kandidat PID **248362** dan helper kandidat
PID **248367** sempat `listening` sekitar **00:57:39.337**, tanpa marker error.
Rollback mulai menghentikan keduanya sekitar **00:57:39.396**. Ini bukan bukti
bahwa layanan kandidat gagal start. Pemeriksaan identitas executable/readiness
terlalu dini merupakan kemungkinan, bukan diagnosis terkonfirmasi: unit memakai
`Type=simple`, sementara harness langsung memeriksa `is-active`, PID, dan hash
executable tanpa polling readiness. Sumber: harness
`rast-deploy-20261206-verify.py` dan kedua `*-journal-summary.json`.

H5 anaconda3/prowlarr/gopeed/multica serta penolakan alist/dockhand **belum diuji
lewat API kandidat**. Replay offline tidak menggantikan gate live tersebut.
`POST /api/admin/app-shortcuts` tidak pernah dijalankan. Inspeksi Docker
read-only telah membuktikan publikasi alist **5244/tcp ke host 5244** dan dockhand
**3000/tcp ke host 3003**, tetapi respons URL app dan daftar shortcut kandidat
belum diuji.

### Pemulihan dan pemeriksaan akhir

**Rollback biner/database selesai dan layanan lama kembali aktif. Pemeriksaan
preservasi ketat tidak identik penuh karena namespace mount web berubah.**
`rollback.json`, **00:57:40**, mencatat ketiga layanan RAST dihentikan sebelum
pemulihan SQLite dan penggantian biner. DB hasil migrasi beserta sidecar yang
masih ada diarsipkan terpisah. Backup konsisten dipulihkan dengan UID/GID/mode
asli, kemudian worker, helper, dan web dijalankan menggunakan biner lama.

| Pemeriksaan akhir | Hasil dan sumber bukti lokal |
|---|---|
| Layanan | `final-rollback.json`, **01:06:48**: web PID **248405**, worker **248403**, helper **248404**, semuanya aktif dan `NRestarts=0`; seluruh hash executable proses cocok dengan biner lama. Status enabled/disabled tidak berubah. |
| Database/akun | Skema kembali **v41**, `app_shortcuts` tidak ada, `quick_check=ok`. Seluruh baris tabel koeksistensi/katalog kembali cocok dengan backup. Satu akun lama terpreservasi; setelah login verifikasi rollback, hanya `users.last_login_at` berubah. Sumber: `rollback.json`, `rollback-database-comparison.json`, `rollback-account-assessment.json`. |
| Handshake lama | `rollback-handshakes.json`: worker `op=version`, `ok=true`; helper root **exit 0**, rast **exit 0**, keduanya `on`; nobody ditolak **exit 3**. |
| API lama | `rollback-api.json`, **01:05:02**: login fresh **200**, report CasaOS **200**, `dockerAvailable=true`, worker reachable, CasaOS terdeteksi dan AppData readable. |
| Container dan layanan lain | Seluruh ID, state, `StartedAt`, restart count, port, mount, dan label Compose container cocok. Layanan non-RAST yang disnapshot tidak berubah, termasuk CasaOS PID **1331**, `NRestarts=0`. Journal CasaOS pada snapshot akhir memiliki **0 marker fatal**. |
| Hash dan metadata | Biner lama, backup upstream asli, konfigurasi RAST/CasaOS/Samba, fstab, unit, sumber Compose/`.env` yang disnapshot, identitas, dan metadata direktori persisten cocok dengan baseline. Hash file dicatat tanpa menyalin isi environment app. |
| Mount host | `/proc/1/mountinfo` identik byte-for-byte dengan baseline. Tidak ada perintah mount/unmount/remount host yang dijalankan. |
| Mount web | `/proc/<web-pid>/mountinfo` berubah dari **74 menjadi 72 entri**. Raw equality **gagal**. Diff ternormalisasi kehilangan `/run/user/112` dan `/run/user/112/doc`; sebagian mount yang diwarisi web berubah ke read-only/nosuid, tanpa perubahan backing source/device pada entri yang dibandingkan. Sumber: `rollback-mount-diff.json`. |
| Hasil agregat | `final-rollback-assessment.json`: **13/14 checks cocok**, `strict_pass=false`; satu mismatch adalah mountinfo namespace web. PID RAST berubah sesuai restart yang diotorisasi. Direktori socket runtime tidak dianggap identik inode setelah restart. |

Perbedaan namespace web harus tetap dilaporkan, bukan dihapus dari gate agar
hasil tampak lulus. Unit yang hash-nya tidak berubah memakai
`ProtectSystem=strict`, `ProtectHome=yes`, dan `PrivateTmp=yes`. Opsi tersebut
konsisten dengan namespace baru yang lebih ketat, tetapi tidak membuktikan
penyebab seluruh diff. Host mount dan metadata container tetap identik.

Tidak ada perubahan biner/config CasaOS, konfigurasi Samba, fstab, lifecycle
container, atau penulisan ke `/DATA` oleh prosedur ini. Tidak ada prune maupun
`POST` adopt/import/handover. Backup tetap tersedia; hasil ini bukan izin
cutover atau retry deployment.

Sebelum retry, operator perlu menyiapkan pencatatan hasil setiap sub-check,
polling terbatas untuk executable/socket readiness, dan klasifikasi diff
namespace web yang eksplisit. Itu rekomendasi perbaikan harness, belum
dijalankan sebagai retry live. Deployment ulang memerlukan instruksi owner
berikutnya.

## Prasyarat

- Pastikan target adalah VM Linux disposable dalam sesi yang terpisah dari PC
  aktif. Jangan teruskan bila target belum bisa dipastikan. VM harus punya
  Docker daemon sendiri serta `/DATA` baru. Tidak boleh ada mount, socket,
  Docker context, atau shared folder yang menunjuk ke host aktif.
- Jalankan CasaOS asli di VM. Catat versi CasaOS, `docker version`, dan
  `docker compose version`. Gunakan biner RAST kandidat yang sama untuk server
  dan worker. Untuk layout bawaan CasaOS (`/var/lib/casaos/apps`), jalankan
  juga storage helper RAST di VM dengan biner kandidat yang sama. Helper perlu
  membaca file Compose milik root; jangan ubah izin file untuk meluluskan uji.
  Catat SHA-256 binernya dan sumber build. Jalankan hanya di VM,
  misalnya lewat [`scripts/run-local.sh`](../scripts/run-local.sh) dengan
  direktori data baru. Jika perlu akses browser dari luar VM, gunakan SSH tunnel
  alih-alih membuka port RAST ke publik.
- Siapkan satu aplikasi dummy melalui CasaOS, bukan dengan `docker compose up`
  manual. Gunakan Compose dengan `name:` literal, bind mount data ke AppData
  dummy, dan isi file sentinel dengan data sintetis. Jika memakai `.env`,
  gunakan nilai fiktif. Jangan mengubah versi sumber atau container setelah
  baseline diambil.

## Urutan uji

1. **Baseline.** Catat direktori aplikasi dan path Compose yang dipakai CasaOS.
   Gunakan `docker ps -a` dengan filter label `com.docker.compose.project`
   untuk menemukan seluruh container project. Ambil hanya ID, `StartedAt`,
   mount/volume (tipe, sumber atau nama, tujuan, dan mode tulis), dan label
   Compose (`project`, `service`, `project.working_dir`,
   `project.config_files`, dan `oneoff`) dari `docker inspect --format`.
   Urutkan berdasarkan ID. Catat hasil `sha256sum` untuk Compose asli, sentinel,
   dan `.env` dummy jika ada. Jangan simpan `docker inspect` lengkap, isi `.env`,
   token, atau arsip direktori staging RAST.
2. **Preview dan registrasi.** Buka **Adopt to Store** dari halaman migrasi
   CasaOS. Cocokkan project dan jumlah container terverifikasi di preview dengan
   baseline: setiap service harus punya container non-one-off dengan label
   yang mengarah ke satu berkas Compose sumber yang sama. Konfirmasi adopsi.
   Pastikan registrasi muncul di CasaOS Store dan tidak ada deployment yang
   diantrekan. Ambil ulang pengukuran langkah 1 dan bandingkan dengan baseline.
   Jika ada perbedaan, hentikan uji positif dan simpan temuan; jangan melakukan
   lifecycle atau uninstall untuk merapikan hasil.
3. **Detach.** Pilih **Detach from RAST**, bukan **Uninstall**. Pastikan
   registrasi hilang dan tidak ada peringatan cleanup. Pastikan `compose.yaml`
   dan `.env` salinan RAST sudah tidak ada tanpa membaca isinya. Ambil ulang
   pengukuran langkah 1. Bandingkan ID container, `StartedAt`, mount, label, dan
   semua checksum dengan baseline; tidak satu pun boleh berubah.
4. **Kontrol negatif.** Setelah detach, salin Compose dummy ke subdirektori
   AppData VM lain yang belum dipakai. Pertahankan `name:` yang sama dan salin
   `.env` dummy bila perlu untuk membuat sumber valid. Jangan jalankan salinan
   itu. Uji preview dan permintaan registrasi terkonfirmasi dari direktori
   salinan, memakai sesi admin staging. Keduanya harus ditolak karena label
   Docker menunjuk ke sumber asli. Pastikan registrasi dan deployment baru tidak
   muncul dan pengukuran baseline tetap sama.

## Bukti lulus dan pemulihan

Simpan tiga snapshot (baseline, setelah registrasi, setelah detach), hasil
kontrol negatif, dan versi komponen. Gate hanya lulus jika preview cocok,
registrasi muncul lalu hilang, kontrol negatif ditolak, dan snapshot sama.
Jangan anggap keberhasilan mencocokkan label sebagai bukti konfigurasi runtime
identik dengan file di disk.

Detach membatalkan registrasi RAST, bukan rollback lifecycle. Jika uji menyimpang,
biarkan VM dan bukti apa adanya untuk diagnosis. Setelah bukti disimpan,
VM staging boleh dibuang; jangan menyalin database, konfigurasi, atau `.env`
staging kembali ke PC aktif.

## Hasil staging — 4 Desember 2026

Uji API dijalankan di VM KVM terisolasi dengan CasaOS `v0.4.15`, Docker
`29.1.3`, dan Compose `2.40.3`. Kandidat RAST dibangun dari `cb3f187` dengan
patch dukungan lokasi Compose bawaan CasaOS. SHA-256 biner:
`cff5ae03439795fd8464fba2b8d18536bddad4c853e0bdf8d3016311230a4206`.

- CasaOS memasang `phase5dummy` dengan Compose di
  `/var/lib/casaos/apps/phase5dummy/docker-compose.yml` dan data di
  `/DATA/AppData/phase5dummy/data`. Akun server RAST dan worker tidak dapat
  membaca Compose asli secara langsung; storage helper membacanya tanpa
  perubahan izin.
- Inventaris menandai sumber native. Preview memberi HTTP `200` dan
  memverifikasi satu container. Registrasi muncul di Store tanpa antrean
  deployment. Detach menghapus registrasi dan salinan staging tanpa peringatan.
- ID, status berjalan, waktu mulai/berhenti, hitungan restart, mount, label
  container, serta SHA-256 Compose dan sentinel sama pada ketiga snapshot.
  Dummy ini tidak memakai `.env`.
- Salinan Compose yang valid tetapi tidak sesuai label Docker ditolak dengan
  HTTP `409` di preview dan registrasi. Snapshot tetap sama.
- Alur browser headless (Chrome CDP) terverifikasi end-to-end pada aplikasi
  `phase5browser` dengan variabel rahasia `.env`: pratinjau berhasil (HTTP 200),
  nilai rahasia tidak pernah bocor ke DOM tampilan, dialog konfirmasi disetujui,
  registrasi tersimpan di Store tanpa restart container, dan detach dari tab
  Installed di CasaOS App Store berhasil mengembalikan status tanpa merusak
  container maupun data.
- Tidak ada deploy atau restart RAST maupun Docker di PC aktif.

## Hasil uji mount awal — 4 Desember 2026

**Uji awal: gate ownership mount gagal.** Registrasi metadata berhasil tanpa perubahan mount
atau data, tetapi laporan ownership tidak beralih ke RAST. Uji ini tidak
membuktikan adopsi mount yang dibuat CasaOS di luar `/DATA`.

### Lingkungan dan metode

- Target tetap VM KVM `rast-phase5`, 2 vCPU dan RAM 2 GiB, tanpa NIC, shared
  folder, atau socket host. Tidak ada Cargo build/test yang berjalan bersamaan.
- Server, worker, dan storage helper memakai biner kandidat yang sama dengan
  `target/debug/rast` lokal. Tidak ada build baru pada sesi uji mount ini.
  SHA-256 kandidat:
  `03e3ddbf00fb18fc9de7b60ce9357fa33e8f2bd4c5150cacab6054a02a40fede`.
  Endpoint RAST hanya mendengarkan `127.0.0.1:18720` di dalam VM.
- Volume block LXD baru `phase5-mount-20261204` berukuran 128 MiB dipasang
  sebagai disk tambahan VM, bukan disk atau direktori host aktif. Disk kosong
  diverifikasi sebelum dipartisi. Partisi ext4 64 MiB dengan UUID dipasang
  manual di `/DATA/phase5-mount-proof`; partisi ext4 62 MiB tanpa UUID menjadi
  kontrol negatif di `/DATA/phase5-no-uuid`.
- Sentinel sintetis ditulis sebelum baseline, lalu mount diubah menjadi
  `ro,nosuid,nodev,noexec,relatime`. Setelah itu diambil snapshot mountinfo
  termasuk mount ID, checksum sentinel dan `/etc/fstab`, serta identitas,
  status, waktu mulai/berhenti, restart count, dan mount dua container dummy.
  Compose, `.env` dummy, dan sentinel app hanya diambil checksum-nya.
- Kedua container dummy berstatus berhenti pada baseline setelah boot VM.
  Uji ini membuktikan status tersebut tidak berubah, bukan pelestarian
  container yang sedang berjalan. Bukti container berjalan pada uji aplikasi
  sebelumnya tetap terpisah.
- Permintaan memakai sesi admin dan CSRF melalui loopback VM. Bukti hanya
  menyimpan respons dan metadata uji; password, cookie, token, isi `.env`,
  dan database tidak disalin keluar VM.

### Hasil API dan batas gate

1. `POST /api/admin/storage/casaos/mounts/adopt` untuk
   `/DATA/phase5-mount-proof` memberi HTTP `200`. Satu row `managed_mounts`
   mencatat UUID filesystem yang sesuai, `desired_state=mounted`,
   `readOnly=true`, dan opsi tambahan `relatime`. Satu audit
   `casaos.mount.adopt` berhasil dicatat.
2. Snapshot sebelum dan sesudah adopsi sama: mount ID dan opsi, metadata dua
   container, serta seluruh checksum tidak berubah. Jumlah
   `storage_operations` tetap nol; tidak ada mount job yang diantrekan.
3. `GET /api/admin/storage/casaos` memasukkan path itu ke `adoptedMounts`,
   tetapi `mounts[].owner` masih `casaos`, bukan `rast`. Pada kandidat awal,
   `mount_owner` di `src/host_storage/casaos.rs` mengevaluasi aturan prefix
   `/DATA` sebelum daftar managed mount. Ini bertentangan dengan kontrak
   `adopt_casaos_mount` di `src/host_storage/jobs.rs` yang menyatakan laporan
   koeksistensi akan menyebut mount hasil adopsi sebagai milik RAST.
4. Kontrol negatif ditolak tanpa perubahan desired state, operation journal,
   mount, container, atau checksum: path tidak teramati mendapat HTTP `404`;
   `/proc` (pseudo filesystem), `/boot` (owner `system`), dan partisi tanpa
   UUID masing-masing mendapat HTTP `400`.
5. Setelah temuan ownership disimpan, partisi ber-UUID yang sama juga
   dipasang read-only di `/mnt/phase5-mount-proof` untuk kontrol di luar
   `/DATA`. Laporan menyebut owner `unknown`; permintaan adopsi ditolak HTTP
   `400` dengan pesan `mount is not CasaOS-owned (owner: unknown)`. Database
   mount dan mountinfo tidak berubah selama permintaan itu. Karena mount
   ini sintetis dan bukan buatan CasaOS, penolakan ini bukan bukti kegagalan
   mengambil alih mount CasaOS nyata. Jalur positif non-`/DATA` tetap belum
   terbukti; aturan penentuan ownership perlu dicocokkan dengan target itu.

Assertion awal harness sempat mensyaratkan `nosuid,nodev,noexec` tersimpan
sebagai opsi tambahan. Itu bukan kontrak produk: `ALLOWED_MOUNT_OPTIONS`
hanya mengizinkan `noatime` dan `relatime`, sedangkan `mount_flags` selalu
menambahkan tiga flag aman tersebut. Penilaian assertion dikoreksi tanpa
mengulang permintaan adopsi positif atau mengubah bukti asli. Hanya pemeriksaan
peralihan label ownership yang tetap gagal pada hasil penilaian akhir.

### Bukti tersimpan dan pekerjaan tersisa

Bukti asli dan hasil penilaian disimpan di `/opt/phase5-test/` dalam VM:

- `evidence-mount-proof-20261204.json`, SHA-256
  `5a7fe85fb772f5011356c352b2f61ee7ccd7589b584d58f5c14c7097f14623a6`.
- `evidence-mount-proof-assessed-20261204.json`, SHA-256
  `e2784c0dd3355b0cbc4f16128eec54ed93671bf878d6a1b2db3d482263b9aa0b`.

Salinan JSON bukti dan skrip uji ada di host pada
`/tmp/rast-mount-proof.7IwvVepo/`; direktori sementara ini bukan penyimpanan
arsip permanen. Row managed mount dan volume uji tetap disimpan untuk
investigasi. VM sudah dihentikan dan proses QEMU sudah tidak ada. Mount manual
bukan konfigurasi `/etc/fstab`; jangan menganggap mount masih terpasang saat
VM dinyalakan lagi.

Pada akhir uji awal, perbaikan ownership dan pembuktian mount CasaOS nyata
masih terbuka. Reconciliation setelah restart, remount/unmount, adopsi ulang,
pembatalan adopsi mount, handover lifecycle, SMB, dan cutover belum diuji.
Tidak ada kode produk yang diubah selama uji awal ini. Perbaikan lokal dan
hasil uji ulang ownership serta adopsi ulang dicatat pada bagian berikut.
RAST, Docker, dan `/DATA` pada host aktif tidak disentuh.

## Perbaikan dan uji ulang ownership mount — 4 Desember 2026

**Regresi ownership dan retry adopsi lulus pada fixture sintetis di VM.**
Hasil ini memperbaiki kegagalan label pada uji awal, bukan meluluskan seluruh
Phase 5 atau membuktikan provenance mount CasaOS nyata.

### Perubahan lokal

- `mount_owner` memberi prioritas pada path yang tercatat secara persis di
  `managed_mounts` sebelum aturan default prefix `/DATA`. `/DATA` sendiri
  dan mount sistem `/`, `/boot`, `/boot/efi` tetap dilindungi. Mount anak
  atau mount lain dengan nama berawalan sama tidak ikut menjadi milik RAST.
- Kelayakan `adopt_casaos_mount` tetap diperiksa menggunakan ownership default
  tanpa daftar managed mount. Ini mempertahankan retry adopsi yang sebelumnya
  aman: perubahan label laporan menjadi `rast` tidak membuat retry ditolak
  sebagai mount non-CasaOS. Mount `/mnt` yang tidak dikenal tetap ditolak;
  tidak ada perluasan aturan provenance.
- Dua tes regresi ditambahkan. Tes transisi gagal sebelum perbaikan dengan
  hasil `casaos` alih-alih `rast`, lalu lulus setelah perbaikan. Tes juga
  mencakup pencocokan path persis, mount anak/sibling, penghapusan path dari
  daftar managed, mount sistem dan root `/DATA` meskipun ada dalam daftar
  managed, serta konfigurasi direktori RAST di bawah `/DATA`.

Verifikasi lokal dilakukan bergantian dengan VM, memakai satu Cargo job:

```sh
cargo fmt --all -- --check
cargo test -j 1 --lib host_storage:: -- --test-threads=1
cargo build -j 1 --bin rast
git diff --check
```

Seluruh pemeriksaan tersebut lulus; filter tes storage menjalankan **68 tes**.
Ini bukan klaim seluruh suite atau CI macOS sudah lulus. Kandidat berasal dari
`17077d8` ditambah perubahan lokal di `src/host_storage/casaos.rs` dan
`src/host_storage/jobs.rs`, tanpa commit atau push. SHA-256 biner:
`fa77236bf2fe92beddb8ab0bb869be055cb71430e2e283d8eb460115a24004f1`.

### Hasil runtime

- VM dan volume sintetis yang sama digunakan kembali tanpa format ulang atau
  penulisan data sumber. Tiga fixture dipasang manual dengan opsi
  `ro,nosuid,nodev,noexec,relatime` sebelum server dimulai.
- Kandidat baru disimpan sebagai `/opt/phase5-test/rast-mount-owner-fixed`.
  Server, worker, dan helper memakai biner ini serta direktori baru
  `/opt/phase5-test/mount-owner-retest-20261204/`. Kandidat lama, database
  staging lama, dan bukti kegagalan sebelumnya tidak ditimpa. Direktori state
  baru menghindari reconciliation otomatis terhadap row uji lama saat boot.
- Sebelum adopsi, `/DATA/phase5-mount-proof` ber-owner `casaos` dan database
  baru belum punya managed mount. Permintaan adopsi memberi HTTP `200` dan
  membuat tepat satu row dengan UUID yang sesuai, `readOnly=true`, opsi
  tambahan `relatime`, dan `desired_state=mounted`. Sesudahnya laporan
  menampilkan owner `rast` dan satu path yang sama dalam `adoptedMounts`.
- Adopsi ulang memberi HTTP `200` dengan respons yang sama. ID row dan
  metadata mount tetap sama, tidak ada duplikasi, dan owner tetap `rast`.
- Mount ID, sumber, opsi, metadata dua container dummy yang sedang berhenti,
  serta checksum sentinel, Compose, `.env` dummy, dan `/etc/fstab` tidak
  berubah setelah adopsi maupun retry. Checksum database staging lama,
  kandidat lama, dan kedua berkas bukti lama juga tidak berubah. Tidak ada
  operasi storage yang diantrekan; `storage_operations` tetap kosong.
- Lima kontrol negatif ditolak sebelum uji positif tanpa perubahan baseline:
  mount tidak teramati mendapat HTTP `404`; `/proc`, `/boot`, partisi ext4
  tanpa UUID, dan fixture `/mnt/phase5-mount-proof` masing-masing mendapat
  HTTP `400`. Laporan setelah adopsi tetap memberi owner `casaos` untuk
  fixture `/DATA` yang belum diadopsi, `unknown` untuk fixture `/mnt`, dan
  `system` untuk tiga mount sistem.
- Ketiga unit kandidat aktif selama pengujian, dengan endpoint RAST hanya
  pada loopback VM. VM sudah dihentikan sesudah bukti disalin; proses QEMU,
  Cargo, dan rustc tidak ada pada pemeriksaan akhir. Layanan/Samba, Docker,
  serta `/DATA` host aktif tidak diubah.

### Bukti dan batas kelulusan

Bukti baru: `/opt/phase5-test/evidence-mount-owner-fixed-20261204.json` di VM,
dengan salinan di `/tmp/rast-mount-owner-retest.va8jYjC6/` pada host. SHA-256:
`f36a5b885ea4dc27a693f7eef670eada1f5d5dd5b343d2ecac77b40785bf7315`.
Direktori sementara host juga menyimpan launcher, harness, `build-proof.json`,
dan patch sumber kandidat. Tidak ada password, token, cookie, isi `.env`,
atau salinan database yang diekspor sebagai bukti.

Seluruh 17 pemeriksaan hasil runtime harness lulus, termasuk retry dan
preservasi bukti lama. Kelulusan ini hanya berlaku untuk regresi ownership
pada mount sintetis. Adopsi mount CasaOS dengan provenance nyata,
reconciliation setelah restart, remount/unmount, pembatalan adopsi, handover
lifecycle, SMB, backup/restore, dan cutover tidak dibuktikan oleh uji ulang ini.
Mount manual tidak dipulihkan lewat fstab saat boot berikutnya. Kandidat dan
state baru juga tidak diaktifkan otomatis saat boot; periksa dan siapkan
fixture sebelum menjalankan server lagi. Seluruh perubahan repo dibiarkan
lokal untuk direview, tanpa commit atau push.

## Hasil restart dan detach mount — 4 Desember 2026

**Lulus untuk mount sintetis yang tersedia saat startup dan pembatalan metadata
adopsinya.** Owner tetap `rast` dan row `managed_mounts` tetap utuh setelah
restart proses RAST serta reboot VM. Setelah detach, owner kembali ke `casaos`
dan row tersebut tidak muncul lagi setelah restart maupun reboot berikutnya.
Kelulusan reboot memakai fixture boot khusus VM, bukan remount otomatis RAST.

### Lingkungan dan baseline

- Target hanya VM KVM `rast-phase5`, 2 vCPU dan RAM 2 GiB. Profil dan NIC VM
  kosong; hanya root disk serta volume block LXD `phase5-mount-20261204`
  terpasang, tanpa direktori, mount, atau socket host yang dibagikan.
- Sumber kandidat adalah commit `1e0ddad58a314150244c93b6611239c67dea12bd`
  pada branch `fix/casaos-native-adoption`. `cargo build -j 1 --bin rast`
  berhasil saat VM mati dan tidak ada proses QEMU. Build selesai sebelum VM
  dinyalakan; tidak ada Cargo/rustc yang berjalan bersamaan dengan VM.
- Server, worker, dan storage helper memakai biner baru yang sama:
  `/opt/phase5-test/rast-restart-detach-1e0ddad`, SHA-256
  `6bf086ab19be057f0a36578e0f265dfc2e36a640bac299cd86aa19e3370c2750`.
  State baru berada di `/opt/phase5-test/restart-detach-20261204/`.
  Database, kandidat, dan bukti sesi terdahulu tidak ditimpa. Endpoint hanya
  mendengarkan loopback guest `127.0.0.1:18720`.
- CasaOS melaporkan `v0.4.15`; Docker client/server `29.1.3`; Docker Compose
  `2.40.3+ds1-0ubuntu1~24.04.1`. Kedua container dummy tetap berhenti sepanjang
  uji ini. Tidak ada uji lifecycle atau kontinuitas container berjalan.
- Volume ext4 lama digunakan kembali tanpa format atau penulisan sentinel.
  Serial disk guest `lxd_mount--proof`, partisi `/dev/sdb1`, UUID
  `1ae016ef-fa20-43be-a2d8-de8c80d67ad0`, target
  `/DATA/phase5-mount-proof`, opsi `ro,nosuid,nodev,noexec,relatime`.
- Untuk menguji reboot dengan mount yang sudah tersedia, launcher memasang
  empat unit systemd baru **di guest saja**: `phase5-reconcile-fixture.service`
  memasang UUID tersebut read-only sebelum `phase5-reconcile-web.service`;
  worker dan helper memakai `phase5-reconcile-worker.service` serta
  `phase5-reconcile-helper.service`. Tidak ada perubahan `/etc/fstab`, unit
  CasaOS, Docker, atau Samba. Unit ini hanya fixture uji, bukan implementasi
  takeover boot CasaOS atau remount oleh RAST.
- Baseline menyimpan mountinfo termasuk mount ID, identitas/status/waktu
  mulai-berhenti/restart count/mount dua container, dan 28 checksum file:
  sentinel, Compose dan `.env` dummy, data app dummy, `/etc/fstab`, konfigurasi
  CasaOS/Samba, serta beberapa database, biner, dan bukti staging terdahulu.
  Permintaan API memakai sesi admin dan CSRF; nilai kredensial tidak disimpan
  dalam bukti.

### Urutan dan hasil runtime

| Langkah | Owner laporan | Row managed | Mount ID fixture | Hasil |
| --- | --- | --- | --- | --- |
| Baseline sebelum adopsi | `casaos` | 0 | 56 | Lulus |
| Adopsi melalui API | `rast` | 1 | 56 | Lulus |
| Restart server, worker, helper | `rast` | 1, identik | 56 | Lulus |
| Reboot VM saat diadopsi | `rast` | 1, identik | 57 | Lulus dengan fixture boot |
| Detach melalui API | `casaos` | 0 | 57 | Lulus |
| Retry detach | `casaos` | 0 | 57 | Lulus |
| Restart server, worker, helper setelah detach | `casaos` | 0 | 57 | Lulus |
| Reboot VM setelah detach | `casaos` | 0 | 58 | Lulus dengan fixture boot |

- Adopsi memberi HTTP `200`, UUID sesuai, dan `readOnly=true`. Row menyimpan
  `desired_state=mounted`, opsi `{"readOnly":true,"options":["relatime"]}`,
  serta `last_error=NULL`. ID row dan seluruh metadata yang diperiksa tetap
  sama sesudah restart proses maupun reboot saat masih diadopsi. Laporan
  `adoptedMounts` tetap hanya memuat target tersebut.
- PID server berubah `1672` menjadi `2522` pada restart pertama, dan `1263`
  menjadi `1940` setelah detach. Tiga boot ID berbeda membuktikan dua reboot
  VM sungguhan. Mount ID dibandingkan identik dalam satu boot; perubahan
  `56 → 57 → 58` lintas reboot adalah mount baru oleh fixture boot. Sumber,
  tipe filesystem, target, dan opsi mount tetap sama.
- Sebelum detach positif, empat kontrol negatif memberi HTTP `400`: tanpa
  `confirm`, target `/DATA`, target `/boot`, dan path `/DATA/../etc`. Row
  adopsi, mount, checksum, serta metadata container tetap utuh.
- Pembatalan dilakukan dengan sesi admin dan header CSRF melalui
  `POST /api/admin/storage/casaos/mounts/detach`, body
  `{"mountPoint":"/DATA/phase5-mount-proof","confirm":true}`.
  Respons pertama HTTP `200` dengan `detached=true`; retry HTTP `200` dengan
  `detached=false`. Keduanya mencatat audit `casaos.mount.detach` sukses.
  Row adopsi dihapus, tetapi mount tidak di-unmount, data tidak dihapus,
  container tidak dipanggil, dan konfigurasi CasaOS tidak diubah. Owner
  `casaos` adalah klasifikasi default `/DATA`, bukan bukti CasaOS menerima
  konfigurasi boot baru atau menjalankan lifecycle mount.
- Seluruh 28 checksum dan metadata kedua container identik di semua snapshot.
  Mountinfo identik pada adopsi, detach, retry, dan restart proses dalam satu
  boot. `storage_operations` kosong sepanjang uji, termasuk setelah kedua
  reboot; tidak ada mount/unmount job yang dibuat. Setelah detach, restart
  maupun reboot tidak membuat ulang row adopsi atau mengembalikan owner RAST.

### Bukti, cleanup, dan batas kelulusan

Bukti runtime berada di
`/opt/phase5-test/evidence-restart-detach-20261204.json` pada VM, dengan salinan
host `/tmp/rast-restart-detach.ZXwlBTmF/evidence-restart-detach-20261204.json`.
SHA-256 keduanya:
`e203a9d941d9e2d2f46183bb774c2519913b9114e3440be8d217d9d3d2316451`.
Launcher dan harness disimpan di direktori sementara host yang sama; salinan
persisten guest adalah `/opt/phase5-test/prepare-restart-detach-20261204.py`
dan `/opt/phase5-test/verify-restart-detach-20261204.py`. Launcher memakai state
baru dan menolak menimpa state; fase awal harness menolak menimpa bukti.
Jangan menjalankan ulang fase awal terhadap hasil yang sudah ada.

Empat gate harness lulus: restart proses saat diadopsi, reboot saat diadopsi,
detach beserta restart proses setelahnya, serta reboot setelah detach. Tes
regresi `cargo test -j 1 --test casaos_api_e2e -- --test-threads=1` sebelumnya
lulus 5/5 pada perubahan yang kini tercatat dalam commit kandidat, termasuk
reopen database dengan device hilang dan guardrail detach. Tes ini terpisah
dari pembuktian VM di atas; kehilangan device tidak diuji di runtime VM ini.

Sesudah bukti disalin, keempat unit uji dinonaktifkan autostart-nya dan tiga
proses RAST kandidat dihentikan. VM kemudian dihentikan; pemeriksaan akhir
menunjukkan `STOPPED` tanpa proses QEMU, Cargo, atau rustc. State dan bukti
baru dipertahankan. Unit fixture yang sudah disabled tidak akan memasang
mount pada boot berikutnya kecuali dijalankan secara eksplisit; jangan mulai
server kandidat dengan asumsi fixture otomatis tersedia. Tidak ada layanan
aktif host, Samba host, Docker host, `/DATA` host, atau mount host yang diubah.

**Belum terbukti:** remount otomatis RAST bila mount `/DATA` belum tersedia
saat startup, disk hilang/berganti di VM, mount ber-provenance CasaOS nyata,
kontinuitas container berjalan, boot takeover CasaOS, SMB, backup/restore,
rollback lifecycle, dan cutover. Uji ini tidak menutup checklist Phase 5 live
host atau memberi izin menghapus CasaOS. Untuk mengulang reboot yang sama,
fixture mount guest harus tersedia sebelum RAST; tanpa prasyarat itu hasil
reboot ini tidak berlaku.

## Hasil handover autostart dan rollback — 4 Desember 2026

**Gate keseluruhan gagal.** Konfirmasi eksplisit, transisi per app, persistensi
setelah restart proses RAST, dan rollback metadata lulus pada fixture AppData.
Namun konflik port dengan bind RAST maupun app lain mendapat HTTP 200, bukan
409. App CasaOS dengan Compose native tidak dapat diimpor lewat endpoint
metadata. Ini kegagalan kandidat yang direproduksi di VM, bukan keterbatasan
jumlah turn atau blokir infrastruktur. Checklist autostart Phase 5 tetap terbuka.

### Lingkungan dan cakupan

- Target hanya VM KVM `rast-phase5`, 2 vCPU dan RAM 2 GiB. Konfigurasi expanded
  LXD diperiksa sebelum boot: profil/NIC kosong, root disk dan volume block
  sintetis lama `phase5-mount-20261204`, tanpa shared folder atau socket host.
  Volume lama tidak diformat, dipasang, dilepas, atau diubah dalam sesi ini.
- Kandidat tetap `/opt/phase5-test/rast-restart-detach-1e0ddad`, SHA-256
  `6bf086ab19be057f0a36578e0f265dfc2e36a640bac299cd86aa19e3370c2750`.
  Sumber produk adalah `1e0ddad58a314150244c93b6611239c67dea12bd`;
  HEAD `4310b20` hanya berbeda dalam dokumentasi. Tidak ada build baru atau
  Cargo/rustc yang dijalankan bersamaan dengan VM.
- Server, worker, dan helper memakai biner yang sama, state baru
  `/opt/phase5-test/handover-20261204/`, serta unit transient guest
  `phase5-handover-web`, `phase5-handover-worker`, dan `phase5-handover-helper`.
  Endpoint hanya mendengarkan `127.0.0.1:18730` di guest.
- Kedua container CasaOS nyata, `phase5dummy-dummy-1` dan
  `phase5browser-dummy-1`, tetap `exited`, dengan Docker restart policy `no`.
  Compose native dan AppData keduanya disalin ke backup privat di state baru
  sebelum uji. Tidak ada Docker `create`, `up`, `start`, `stop`, atau `rm`.
- Uji transisi positif memakai **metadata sintetis**, bukan kedua app native
  tersebut: `phase5-handover-primary` dan `phase5-handover-secondary`, dengan
  Compose di `/DATA/AppData/<app>/compose.yaml`, `restart: "no"`, dan tanpa
  container. Dalam label harness, alias `phase5dummy` menunjuk ke fixture
  `phase5-handover-primary`, dan `phase5browser` ke fixture
  `phase5-handover-secondary`. Bagian snapshot container tetap menunjuk ke
  kedua container CasaOS asli; alias tidak berarti ownership app asli berubah.
- Menurut kontrak `src/host_storage/casaos.rs:894` dan
  `src/api/host_storage.rs:1970`, `handed_over` hanya mencatat pernyataan
  operator bahwa keputusan autostart telah diserahkan dan autostart CasaOS
  untuk app sudah off. RAST **belum memiliki mesin autostart**. Uji ini tidak
  mematikan mekanisme autostart CasaOS nyata atau membuktikan scheduler boot.

### Hasil API dan preservasi

Harness final menyimpan **49 pemeriksaan: 43 lulus, 6 gagal**. Angka enam
bukan enam akar masalah: tiga kegagalan berkaitan dengan layout native
(dua app asli dan satu fixture native); dua kegagalan adalah penolakan konflik
port; satu lainnya adalah konsekuensi ownership berubah setelah konflik lolos.
Pemeriksaan endpoint `/adopt` native dilakukan terpisah setelah harness final.

| Pemeriksaan | Hasil staging |
| --- | --- |
| Handover dengan `{}`, `confirm: false`, atau `confirm: null` | HTTP 400; kedua fixture tetap `casaos`. |
| Handover ID tidak dikenal dengan `confirm: true` | HTTP 404. |
| Handover primary dengan `confirm: true` | HTTP 200, `handed_over`; secondary tetap `casaos`. |
| Handover diulang pada primary | HTTP 400 `autostart is already handed over`. |
| Restart ketiga proses RAST saat handed over | Primary tetap `handed_over`; secondary tetap `casaos`. |
| Revert tanpa konfirmasi benar | HTTP 400; primary tetap `handed_over`. |
| Revert dengan `confirm: true` | HTTP 200, kembali `casaos`. Revert pada state `casaos`, termasuk retry, mendapat 400. |
| Restart ketiga proses RAST setelah revert | Kedua fixture tetap `casaos`. |
| Handover secondary saat ada konflik pada app lain | HTTP 200; revert secondary juga 200. |
| Konflik fixture dengan bind RAST `18730/tcp` | **Gagal:** HTTP 200 dan `handed_over`; seharusnya 409. |
| Konflik dua fixture pada `19891/tcp` | **Gagal:** HTTP 200 dan `handed_over`; seharusnya 409. |
| Impor metadata kedua app native (`apps/{app}/import`) | **Gagal:** HTTP 404 `CasaOS application has no Compose file`. |
| Adopsi metadata kedua app native (`apps/{app}/adopt`) | **Gagal:** HTTP 404 dengan pesan yang sama. Ini bukan endpoint adopsi CasaOS Store. |

Enam snapshot setelah baseline, termasuk dua restart, rollback, kontrol negatif,
dan cleanup, identik dengan baseline untuk:

- ID, image, status, PID, `StartedAt`, `FinishedAt`, restart count/policy,
  mount/volume, dan label Compose kedua container CasaOS asli;
- SHA-256, mode, UID, dan GID 23 file: Compose/AppData asli, konfigurasi CasaOS
  dan Samba guest, `/etc/fstab`, serta biner kandidat;
- hasil `findmnt` (source, target, filesystem, dan opsi), serta status layanan
  Docker, CasaOS, dan Samba guest;
- tabel `jobs` dan managed `apps`, keduanya tetap kosong.

`docker events` selama interval harness final menyimpan **nol event container**.
Audit keberhasilan berisi masing-masing empat import, empat handover, empat
revert, dan empat penghapusan import. Dua handover yang seharusnya ditolak
konflik ikut dalam hitungan ini dan telah direvert saat cleanup. Tidak ada
bukti start/stop container; kontinuitas app yang sedang berjalan tidak diuji
karena kedua container baseline sudah berhenti.

### Dua batas produk yang direproduksi

1. **Port hasil normalisasi Compose terbuang.** Fixture bind berisi
   `ports: ["18730:80"]`. Docker Compose di guest menormalisasikannya menjadi
   `{"mode":"ingress","target":80,"published":"18730","protocol":"tcp"}`.
   `parse_port` pada `src/host_storage/casaos.rs:506` membaca `published`
   hanya dengan `as_u64()`; string tersebut tidak diterima. Mapping impor
   berisi `ports: []`, report segar berisi `portConflicts: []`, dan handover
   tidak mendapat konflik untuk ditolak. Kasus peer `19891/tcp` menunjukkan
   perilaku yang sama. Karena itu guard konflik port **belum aman** pada
   versi Compose staging ini.
2. **Endpoint metadata tidak membaca sumber native.**
   `load_casa_mapping` pada `src/api/host_storage.rs:1527` hanya memakai
   Compose yang ditemukan scan AppData. Kedua app asli memiliki Compose di
   `/var/lib/casaos/apps/<app>/docker-compose.yml`, bukan di AppData, sehingga
   `/import` dan `/adopt` metadata sama-sama 404. Fixture native terpisah
   dengan port `18730` juga 404; pengujian penolakan konflik untuk layout
   native tidak bisa mencapai endpoint handover. Jangan menyimpulkan bahwa
   jalur **CasaOS Store** yang sudah diuji di sesi sebelumnya ikut gagal.

Tidak ada kode produk yang diperbaiki dalam sesi verifikasi ini. Menyalin
Compose asli ke AppData untuk memaksa kelulusan akan menyembunyikan batas
native, sehingga tidak dilakukan.

### Rollback yang benar-benar dijalankan di staging

Prasyarat: sesi admin API kandidat guest yang sudah terautentikasi, Origin
loopback guest, dan token CSRF dari login. Pakai ID import dari API, bukan slug
atau ID app Store. Endpoint berikut relatif terhadap
`/api/admin/storage/casaos`.

1. Ambil `GET /imports` dan temukan row app dengan `autostartState: handed_over`.
   Cocokkan ID dan app sebelum mutasi. Dalam uji ini, primary dan secondary
   serta dua fixture konflik pernah berada di state tersebut.
2. Kirim `POST /imports/{id}/revert-autostart` dengan body
   `{"confirm":true}`. Verifikasi HTTP 200 dan `autostartState: casaos`.
   Body tanpa konfirmasi benar mendapat 400 dan tidak membatalkan handover.
   Jika row sudah `casaos`, jangan menganggap retry 400 sebagai kehilangan data;
   baca kembali state. Revert memang bukan endpoint idempoten.
3. Baca `GET /imports` lagi. Untuk bukti persistensi, restart **hanya ketiga
   proses kandidat guest** tersebut dan periksa state kembali. Ini sudah
   dijalankan untuk primary setelah rollback; tidak ada restart Docker/CasaOS.
4. Bandingkan snapshot container, checksum/mode/ownership data dan sumber,
   mount, serta antrean job dengan baseline. Perbandingan ini lulus. Revert
   hanya mengembalikan keputusan ownership, tidak me-restore data karena
   handover tidak mengubah data tersebut.
5. Jika registrasi metadata juga hendak dibatalkan, lakukan setelah revert:
   `DELETE /imports/{id}`. Ini dijalankan untuk keempat import sintetis;
   `GET /imports` akhirnya kosong. Jangan memakai **Uninstall** atau menghapus
   `/DATA/AppData` aplikasi asli. Detach metadata bukan pengganti revert.

Jika operator sebelumnya mematikan autostart CasaOS nyata secara manual,
`revert-autostart` **tidak** menyalakannya kembali. Pemulihan setting eksternal
itu dan verifikasi boot perlu prosedur/window tersendiri; cabang tersebut
belum dijalankan dan bukan klaim rollback lifecycle yang sudah terbukti.

### Bukti, cleanup, dan pekerjaan tersisa

Semua path berikut berada di `/opt/phase5-test/` dalam VM:

- `evidence-handover-final-20261204.json`, SHA-256
  `68eb7ab9aee4c6201360285e6e7d83f40f1f1613c25357f401a2c9c60b3c331e`;
- `assessment-handover-20261204.json`, SHA-256
  `e7540145d8c24203f927a9c266b6493272417ecffa15d76a2979d6f3baab8d65`;
- `evidence-handover-native-adopt-20261204.json`, SHA-256
  `adc6db1f4d99c904cd84963084d2293bd66c5361ede9c92776556c49e3c7c833`;
- launcher `prepare-handover-20261204.py`, harness
  `verify-handover-final-20261204.py`, dan pemeriksaan tambahan
  `verify-handover-native-adopt-20261204.py`.

Salinan bukti di host hanya berada di direktori scratch baru
`/tmp/rast-handover.J0D4huvw/` (`evidence.json`, `assessment.json`, dan
`native-adopt.json`). Jangan mengarsipkan state RAST atau password/token.
Dua percobaan harness awal gagal sebelum import berhasil: formatter event
Docker salah memakai `.ID` alih-alih `.Actor.ID`, dan mode direktori fixture
terkena umask privat. Harness/hasil awal dipertahankan; hanya hasil final di
atas yang dipakai untuk penilaian. Tidak ada pengulangan yang menimpa bukti.

Sesudah revert dan penghapusan empat import sintetis, semua fixture Compose
baru dipindahkan ke `handover-20261204/final-fixtures/` dan direktori uji kosong
saja yang dilepas. AppData, Compose, data sentinel, konfigurasi, container asli,
serta hasil sesi terdahulu tidak dihapus. Backup privat dan state uji baru
dipertahankan. VM dihentikan setelah pengambilan bukti.

**Syarat uji ulang:** perbaiki pembacaan published port dari Compose dan sumber
native pada jalur metadata, lalu ulangi kontrol konflik dan handover di staging.
Perbaikan produk/build berada di luar sesi verifikasi ini dan memerlukan
persetujuan perluasan pekerjaan. Tidak ada perubahan layanan aktif host,
`/DATA` host, mount host, atau Samba host yang diperlukan. Reboot/autostart app,
handover lifecycle nyata, SMB, restore data aplikasi, cutover, dan penghapusan
CasaOS tetap di luar bukti ini; tidak ada checklist induk Phase 5 yang ditutup.

## Verifikasi ulang handover autostart dan rollback (fixed candidate) — 4 Desember 2026

**Semua 61 gate verifikasi staging lulus.** Perbaikan produk diterapkan pada kode
sumber RAST, diuji secara lokal dengan 42 tes unit `casaos` (1 ignored) dan 5 tes
e2e API, dikompilasi secara serial saat VM mati, dan diverifikasi penuh pada VM
staging KVM `rast-phase5`. Celah port published string, pemetaan metadata native
CasaOS, fail-closed mapping guard, celah parsing IPv6 (`[::]:port:port`), serta
launcher guest telah tertutup dan terbukti bekerja.

### Ringkasan perubahan produk yang diverifikasi

1. **Parser port toleran string dan IPv6**: `parse_port` menerima port target dan
   published baik berupa angka maupun string numerik, dengan validasi batas rentang
   `u16` yang tidak membungkus overflow. `parse_port_string` dan `parse_port_entry`
   mendukung format binding IPv6 dengan tanda kurung siku (seperti `[::]:8080:80`
   dan `[::1]:9090:90`), serta menolak format tidak valid secara aman.
2. **Pemetaan metadata native CasaOS**: `load_casa_mapping_at` dan `map_native_source`
   membaca Compose native `/var/lib/casaos/apps/{app}/docker-compose.yml` melalui
   kontrak storage helper tanpa melonggarkan izin file asli (`0600`/`0700`).
3. **Fail-closed handover guard**: `handover_mapping_complete` menolak handover
   dengan HTTP 503 jika ada aplikasi native atau peer yang memiliki file Compose
   namun pemetaannya belum selesai atau gagal.
4. **Koreksi argumen launcher guest**: Subcommand storage helper disesuaikan menjadi
   `storage helper` (dua token CLI), worker menjadi `worker`, dan web menjadi `serve`.

### Lingkungan pengujian dan biner kandidat

- **Target VM**: KVM guest `rast-phase5` (2 vCPU, 2 GiB RAM, Ubuntu 24.04 LTS),
  tanpa shared folder/socket host.
- **Kandidat biner**: `/opt/phase5-test/rast-handover-candidate-ee94606`,
  SHA-256 `ee9460612fa602ea15c7c899ae3af2add5e92847fb8a8c76c0606ca6b660aac1`.
  Biner dibangun secara serial dengan `cargo build -j 1 --bin rast` saat VM dalam
  kondisi `STOPPED` (tanpa proses QEMU aktif pada host).
- **State direktori runtime**: `/opt/phase5-test/handover-verified-20261204/`,
  endpoint mendengarkan loopback guest `127.0.0.1:18730`.
- **Bukti runtime**: `/opt/phase5-test/evidence-handover-verified-20261204.json`
  pada VM, disinkronkan ke host di `/tmp/rast-handover.J0D4huvw/evidence-handover-verified-20261204.json`.
  SHA-256 kedua file: `e67b79d71527996469a5d22274eb7c97ec128a30f945c57a66b48100c0f0dd5d`.
- **Harness verifikasi**: `/opt/phase5-test/run-verification.py`.

### Matriks hasil pengujian (61/61 PASS)

| Kategori Pengujian | Harapan | Hasil Pengujian |
|---|---|---|
| Penemuan sumber native | `phase5dummy` & `phase5browser` ditemukan | **PASS:** Terdeteksi dalam `rep['apps']` dengan flag `nativeAdoptionSource: true`. |
| Impor metadata native | Impor metadata membaca Compose | **PASS:** HTTP 200, autostart awal `casaos`, mapping services terisi lengkap. |
| Konfirmasi eksplisit handover | Body kosong, `false`, atau `null` ditolak | **PASS:** Ketiganya mendapat HTTP 400. Status autostart tetap `casaos`. |
| Handover autostart berhasil | Body `{"confirm": true}` diterima | **PASS:** HTTP 200, status berubah menjadi `handed_over`. Handover berulang ditolak HTTP 400. |
| Isolasi per app | Handover app A tidak mengubah app B | **PASS:** `phase5dummy` berstatus `handed_over`, `phase5browser` tetap `casaos`. |
| Persistensi handover | Status bertahan setelah restart RAST | **PASS:** Restart kandidat (helper, worker, web) mempertahankan `handed_over`. |
| Konfirmasi eksplisit revert | Body kosong, `false`, atau `null` ditolak | **PASS:** Ketiganya mendapat HTTP 400. Status autostart tetap `handed_over`. |
| Rollback (revert) berhasil | Body `{"confirm": true}` diterima | **PASS:** HTTP 200, status kembali menjadi `casaos`. Revert berulang ditolak HTTP 400. |
| Persistensi rollback | Status bertahan setelah restart RAST | **PASS:** Restart kandidat mempertahankan status `casaos`. |
| Konflik bind RAST (native) | Port 18730 pada app native ditolak | **PASS:** Muncul di `portConflicts` live report; handover ditolak **HTTP 409**. |
| Konflik bind RAST (IPv6 native) | Port `[::]:18730:80` pada native ditolak | **PASS:** Host port 18730 diekstrak; muncul di live report; ditolak **HTTP 409**. |
| Konflik bind RAST (AppData string) | Port `"18730:80"` pada AppData ditolak | **PASS:** Host port 18730 diekstrak; handover ditolak **HTTP 409**. |
| Konflik peer antar-app | AppData vs Native port 19891 ditolak | **PASS:** Handover kedua app ditolak **HTTP 409**. Status keduanya tetap `casaos`. |
| App non-konflik tetap dapat di-handover | App `phase5browser` (port 8080/8081) | **PASS:** Handover berhasil (200), rollback berhasil (200) meski app lain berkonflik. |
| Kontrol integritas container | Tidak ada start/stop container | **PASS:** Stream `docker events` merekam **0 event** selama pengujian. |
| Integritas file, mount, dan service | Konfigurasi dan data tidak berubah | **PASS:** Snapshot status container (`exited`), restart policy (`no`), mounts, file hashes (23 file), findmnt, dan system services identik dengan baseline. |
| Cleanup dan pelepasan metadata | Revert dan detach bersih | **PASS:** Semua metadata import dilepas (DELETE), fixture diarsipkan, snapshot akhir identik dengan baseline. |

### Batas pengujian dan garansi keamanan

- **Sifat handover RAST**: Operasi handover (`handover-autostart`) dan rollback (`revert-autostart`)
  hanya merupakan **operator attestation** (pencatatan status kepemilikan autostart pada database RAST).
  Operasi ini **tidak** menjalankan Docker compose up/down, tidak mengubah restart policy container,
  dan tidak mematikan/menyalakan container secara otomatis.
- **Rollback tanpa kehilangan data**: Rollback mengembalikan status autostart ke `casaos` melalui
  API reversibel tanpa menyentuh file volume aplikasi, database aplikasi, atau konfigurasi Compose.
- **Batas uji yang belum dicakup**: Kontinuitas container yang sedang berjalan saat runtime (karena kedua
  container baseline berstatus `exited`), reboot live host, dan penghapusan fisik paket CasaOS
  tetap di luar cakupan pengujian ini dan belum diuji. Layanan aktif host, mount host, dan `/DATA` host
  sama sekali tidak disentuh.

## Preflight deployment fork live: terblokir rollback database — 5 Desember 2026

**BLOCKED sebelum build/deploy.** Checkout/pull kandidat dan backup biner asli
sudah selesai. Biner live belum diganti dan `rast.service` belum dihentikan
atau di-restart. Fork menjalankan sepuluh migrasi database saat startup;
rollback yang hanya mengembalikan biner belum menjamin pemulihan layanan.
Perubahan dan pemulihan database membutuhkan persetujuan di luar batas tugas
"hanya ganti biner RAST + restart rast.service".

### Tahap yang selesai dan identitas target

Preflight dilakukan **5 Desember 2026 sekitar 00:59–01:03 WIB**.

| Pemeriksaan | Hasil |
|---|---|
| Branch | Checkout `dev-rastplus`, lalu `git pull --ff-only origin dev-rastplus` berhasil |
| Commit kandidat | `4905e5555a39ae7ca854a8839597e4c222dab9ca`, merge PR #2 |
| Biner live | `/usr/local/bin/rast`; `--version` menghasilkan `rast 0.11.0` |
| Metadata biner asli | Root-owned, mode `0755`, 19.749.528 byte, mtime 2 Desember 2026 07:35:28 WIB |
| Backup rollback | **`/usr/local/bin/rast.v0.11.0-orig`**, dibuat dengan preservasi metadata |
| Validasi backup | SHA-256 biner asli dan backup identik; inode biner asli cocok dengan executable PID layanan live |
| Layanan sebelum deployment | `rast.service`, `active/running`, user/group `rast`, working directory `/var/lib/rast` |
| Konfigurasi | `/etc/rast/rast.toml`: bind `192.168.100.40:8720`, data dir `/var/lib/rast`, storage dir `/srv/rast`, worker socket `/run/rast/worker.sock` |
| Anggaran build | Sekitar 3,3 GiB RAM tersedia; tidak ada proses QEMU/Cargo/rustc aktif saat pemeriksaan. Build belum dimulai |

SHA-256 biner asli dan backup:

```text
bf7a96762aeee9ab273469863b77cb04d7e0312a75f7de697694fda67c21d5c4
```

Versi paket pada `Cargo.toml` kandidat juga `0.11.0`. Jika deployment
kemudian disetujui, string versi saja tidak cukup membedakan upstream dan
fork: catat juga commit sumber dan SHA-256 biner release yang benar-benar
dipasang. Belum ada SHA-256 kandidat karena build belum dijalankan.

### Blocker yang dibuktikan

Database `/var/lib/rast/rast.db` diperiksa melalui SQLite URI `mode=ro` dan
`PRAGMA query_only=ON`, hanya membaca metadata migrasi dan jumlah row tabel
operasional, bukan kredensial atau sesi pengguna.

- Database live memiliki **31 migrasi sukses**, versi maksimum **31**.
- Kandidat memuat **41 migrasi**, versi maksimum **41**.
- Semua checksum migrasi yang sudah diterapkan cocok dengan sumber kandidat;
  tidak ada versi live yang hilang dari kandidat.
- Sepuluh migrasi berikut belum diterapkan di host:

| Versi | File migrasi |
|---|---|
| 32 | `0032_login_lockouts.sql` |
| 33 | `0033_window_sessions.sql` |
| 34 | `0034_host_storage.sql` |
| 35 | `0035_storage_confirm_attempts.sql` |
| 36 | `0036_host_trash.sql` |
| 37 | `0037_share_locations.sql` |
| 38 | `0038_casaos_app_imports.sql` |
| 39 | `0039_casaos_store.sql` |
| 40 | `0040_casaos_installed_apps.sql` |
| 41 | `0041_smb_shares.sql` |

Jalur `serve` memanggil `AppState::new` (`src/main.rs`), lalu `db::init`
(`src/state.rs`). `db::connect_with` menjalankan `migrator.run(&pool)`
(`src/db.rs`), sehingga startup fork bukan sekadar penggantian executable.
Database dapat berubah sebelum listener berhasil dibuka. Komentar jalur
pembacaan schema di `src/db.rs` juga menjelaskan bahwa pembukaan biasa oleh
biner yang tidak mengenal migrasi lebih baru dapat gagal. Oleh sebab itu,
backup biner saja tidak cukup untuk menjanjikan rollback ke upstream.

Tidak ada percobaan startup kandidat terhadap database live. Tidak ada
migrasi yang dijalankan, perubahan konfigurasi, adopsi/import/handover,
operasi mount, atau lifecycle container. CasaOS, Docker, Samba, `/DATA`,
mount, dan container tidak diubah oleh operasi preflight. Hanya backup biner
yang dibuat pada host, selain checkout repo dan pencatatan dokumentasi.

### Persetujuan yang diperlukan dan rencana rollback

**Jangan lanjut ke build/deploy sampai cakupan berikut disetujui:**

1. Izinkan snapshot database RAST yang konsisten sebelum startup kandidat,
   dengan metode yang mencakup transaksi WAL; menyalin `rast.db` saja saat
   masih ada transaksi WAL bukan rencana backup yang cukup. Buktikan tidak
   ada writer lain sebelum melakukan pemulihan database.
2. Izinkan penerapan migrasi **32–41** secara otomatis pada startup fork.
   Ini menyentuh state RAST di `/var/lib/rast`, bukan `/DATA`, tetapi tetap
   di luar pembatasan perubahan biner saja.
3. Izinkan rollback yang menghentikan `rast.service`, mengembalikan snapshot
   database yang telah diverifikasi bersama biner asli dari
   `/usr/local/bin/rast.v0.11.0-orig`, lalu menyalakan dan memverifikasi layanan.
   Snapshot tersebut belum dibuat; prosedur pemulihan database belum diuji.
4. Sepakati window verifikasi tanpa perubahan pengguna RAST, karena rollback
   database akan membuang perubahan state RAST setelah snapshot. Jangan
   mengubah CasaOS, Docker, Samba, mount, container, atau layanan worker untuk
   memenuhi prasyarat ini tanpa persetujuan tambahan.

Jika izin diberikan, lanjutkan build release secara serial (`-j 1`) saat VM
mati, verifikasi biner sebelum stop, lalu lakukan penggantian dan healthcheck
sesuai tugas. Bila build gagal sebelum penggantian, biner asli masih terpasang;
jangan mengklaim rollback pernah diuji. Bila deploy/startup gagal, gunakan
rencana rollback database+biner yang sudah disetujui, bukan biner saja.

**Status akhir tahap preflight:** Preflight selesai dan dicatat pada commit
`78bdb5b`. Eksekusi penggantian biner ditunda sampai persetujuan cakupan
database live diberikan oleh operator.

## Deployment fork live ke rast.service — 5 Desember 2026

**BERHASIL DIPASANG (Verifikasi Inti & Non-Interferensi Lolos).** Mengikuti
persetujuan pengguna pada 01:16 WIB yang mengonfirmasi bahwa database live
`/var/lib/rast/rast.db` hanya berisi akun login dan dapat menerima migrasi forward
31 → 41 tanpa seremoni snapshot/rollback database penuh, biner fork release RAST
berhasil dibangun secara serial (`-j 1`) dan dipasang ke `/usr/local/bin/rast`.
Layanan `rast.service` aktif (PID 2259205), listener `192.168.100.40:8720` hidup,
healthcheck `/healthz` merespons `ok`, UI aset valid, migrasi schema 31 → 41
sukses dengan 1 akun admin lama terpreservasi utuh, dan kondisi host lain
(layanan, container Docker, mountinfo, file konfigurasi, `/DATA/AppData`) terbukti
tidak terpengaruh sama sekali.

### Otorisasi dan parameter eksekusi

- **Persetujuan pengguna:** Pengguna menegaskan bahwa database live RAST tidak
  memuat data berharga yang perlu dipertahankan selain akun login; tabel dan data
  terkait CasaOS adalah kapabilitas baru fork yang dibuat oleh migrasi 32–41.
  Pengguna menyetujui deployment biner langsung dengan fallback biner ke
  `/usr/local/bin/rast.v0.11.0-orig` jika terjadi kegagalan fatal.
- **Isolasi sumber daya host:** Staging VM `rast-phase5` dipastikan dalam kondisi
  mati (tidak ada proses QEMU). Sekitar 3,3 GiB RAM tersedia.
- **Kompilasi serial:** Build biner dilakukan di repo branch `dev-rastplus`
  (commit `78bdb5b188c69e90f6ad9bed86bfa498e8e49af1`) dengan instruksi:
  `cargo build --release --locked -j 1`. Kompilasi selesai dalam 8 menit 13 detik
  tanpa lonjakan memori atau gangguan stabilitas host.

### Identitas biner dan bukti penggantian

| Atribut | Nilai |
|---|---|
| Branch / Commit Sumber | `dev-rastplus` @ `78bdb5b188c69e90f6ad9bed86bfa498e8e49af1` |
| Biner Terpasang | `/usr/local/bin/rast` (root-owned, mode `0755`, 21.639.544 byte) |
| SHA-256 Biner Terpasang | `f6564494a86f72c8db42b77bef9349a276a9e0d7a85ccb9e3c46d6db369a689d` |
| Biner Backup (Rollback Target) | `/usr/local/bin/rast.v0.11.0-orig` (mode `0755`, 19.749.528 byte) |
| SHA-256 Biner Backup | `bf7a96762aeee9ab273469863b77cb04d7e0312a75f7de697694fda67c21d5c4` |
| Staged Copy Path | `/usr/local/bin/.rast-fork-78bdb5b.new` (disalin dengan `fsync` dan `chown root:root`) |
| Metode Penggantian | Atomic swap via `os.replace` saat `rast.service` stopped |
| Waktu Stop & Start Service | 5 Desember 2026 01:30:29 WIB (downtime peralihan ~0,1 detik) |

### Verifikasi layanan, runtime, dan antarmuka web

1. **Status Systemd:**
   - `rast.service` berstatus `active (running)`, SubState `running`, `NRestarts=0`.
   - Main PID baru: **`2259205`**.
   - Checksum file executable running process (`/proc/2259205/exe`) identik dengan
     SHA-256 kandidat biner (`f6564494...`).
2. **Listener Jaringan:**
   - Listener TCP `192.168.100.40:8720` aktif terikat ke PID `2259205`.
3. **Endpoint HTTP & Bootstrap:**
   - `GET /healthz` merespons string `ok` (HTTP 200).
   - `GET /api/bootstrap` merespons `{"setupRequired": false}` (menegaskan sistem
     telah memiliki konfigurasi akun dan tidak membutuhkan wizard setup baru).
4. **Validasi Antarmuka Web (UI Assets):**
   - `GET /` mengembalikan dokumen HTML yang mereferensikan aset frontend build:
     `/assets/index-BWKERWkF.js` dan `/assets/index-C_PbOqcq.css`.
   - Kedua aset diunduh dari server live dan hash SHA-256-nya diverifikasi cocok
     100% dengan artefak frontend lokal (`frontend/dist/`):
     - JS: `a18063437d0592d20fb5f8ebc31c74a97c645648725b9ecd936b6c8e9c877c93`
     - CSS: `a881a97236b50cf69c3cc458ff26c6d7d3b4d5881f26868b15ada737a952f9ac`

### Migrasi database dan preservasi akun

Startup biner fork secara otomatis mengeksekusi migrator SQLx terhadap database
`/var/lib/rast/rast.db`:

- **Migrasi forward 32–41:** Sepuluh migrasi baru diterapkan secara berurutan
  (`0032_login_lockouts.sql` hingga `0041_smb_shares.sql`).
- **Verifikasi tabel `_sqlx_migrations`:** Terdapat tepat 41 migrasi sukses
  (`success = 1`), versi tertinggi **41**. Seluruh checksum SHA-384 migrasi 1–41
  cocok dengan file sumber di repo.
- **Preservasi akun pengguna:** Tabel `users` diverifikasi sebelum dan sesudah
  deployment via SQLite read-only mode. Terdapat 1 akun pengguna terdaftar.
  Kolom autentikasi (`id`, `username`, `password_hash`, `role`) menghasilkan digest
  SHA-256 yang identik sebelum dan sesudah migrasi; tidak ada akun yang terhapus,
  ter-reset, atau berubah hash password-nya.

### Hasil audit non-interferensi host live

Perbandingan komprehensif antara baseline sebelum deploy (`before.json` pukul 01:20 WIB)
dan sesudah deploy (`after.json` pukul 01:36 WIB) dijalankan menggunakan script
`/tmp/rast-deploy-after-20261205.py`:

| Parameter Host | Evaluasi | Bukti |
|---|---|---|
| Layanan host lain | **PASS:** `other_services_unchanged = true` | Unit `casaos`, `casaos-app-management`, `casaos-local-storage`, `casaos-gateway`, `casaos-message-bus`, `casaos-user-service`, `docker`, `smbd`, `nmbd`, dan `rast-terminal` mempertahankan PID, ActiveState, dan ExecMainStartTimestamp yang identik. |
| Container Docker | **PASS:** `containers_unchanged = true` | Semua container (status, ports, mounts, restart policy) identik 100%. |
| Mount host | **PASS:** `mountinfo_unchanged = true` | Isi `/proc/self/mountinfo` tidak mengalami perubahan sedikit pun; mount `/DATA` dan disk tetap utuh. |
| File konfigurasi | **PASS:** `config_hashes_unchanged = true` | SHA-256 file `/etc/rast/rast.toml`, `/etc/casaos/casaos.conf`, `/etc/casaos/app-management.conf`, `/etc/samba/smb.conf`, `/etc/samba/smb.casa.conf` identik. |
| Direktori data `/DATA/AppData` | **PASS:** `appdata_top_level_names_unchanged = true` | Daftar subdirektori aplikasi di `/DATA/AppData` identik. |
| Biner cadangan rollback | **PASS:** `rollback_binary_unchanged = true` | `/usr/local/bin/rast.v0.11.0-orig` utuh dan hash-nya tidak berubah (`bf7a9676...`). |

### Batas pengujian, catatan penting, dan status

1. **Status login pada healthcheck awal (01:30 WIB): BELUM diuji.**
   Saat itu, pemeriksaan hanya membuktikan preservasi akun dan hash password
   serta `setupRequired: false`; login interaktif belum dilakukan. Batas ini
   kemudian ditutup: pengguna mengonfirmasi dashboard terbuka dengan akun lama
   pada 5 Desember 2026 02:42 WIB, dan tes login API yang diotorisasi pengguna
   berhasil pada 02:53 WIB. Lihat hasil validasi live read-only di bawah.
2. **Interupsi tool lingkungan:**
   Pemeriksaan lanjutan pascadeploy sempat terhenti sejenak oleh kesalahan
   lingkungan tool (`run_officejs is not available here`). Hal ini bukan merupakan
   kegagalan deployment ataupun gangguan pada layanan host; instalasi biner,
   migrasi, restart service, dan verifikasi non-interferensi telah selesai
   dieksekusi dan bukti tersimpan lengkap di host.
3. **Arsip bukti deployment:**
   Seluruh log, hash, dan snapshot bukti tersimpan di direktori privat berizin `0700`:
   `/var/backups/rast-deploy-20261205T012000+0700/` yang memuat `before.json`,
   `build.json`, `cargo-build.log`, `deployment.json`, `bootstrap-after.json`, dan
   `after.json`.

## Validasi live read-only — 5 Desember 2026

**PASS TERBATAS: autentikasi, inventaris AppData, dan mount namespace RAST cocok;
mapping native, runtime container melalui RAST, serta konflik port belum tervalidasi.**
Tidak ditemukan mismatch pada field yang dapat dibandingkan. Tidak dilakukan
adopsi, impor, handover, perubahan konfigurasi, restart layanan, mount/unmount,
atau operasi lifecycle container. Kekurangan kapabilitas dicatat di bawah,
bukan dianggap sebagai keberhasilan pengujian adopsi.

### Sumber bukti, waktu, dan batas otorisasi

- Pengguna mengonfirmasi login dengan akun lama dan dashboard terbuka pada
  **5 Desember 2026 02:42 WIB**; ini menutup pemeriksaan login deployment.
- Ringkasan respons browser yang diberikan pengguna memiliki
  `generatedAtMs = 1796413397589`, tepat **02:43:17.589 WIB**. Pesan berisi
  ringkasan field dan daftar aplikasi, bukan arsip JSON lengkap; karenanya
  ringkasan itu tidak dijadikan bukti perbandingan byte-for-byte.
- Ground truth dikumpulkan pada **02:46–02:53 WIB** melalui mountinfo shell
  dan proses RAST, `df -PT`, metadata Docker/label Compose, pemindaian direktori
  AppData, metadata/checksum Compose native, `testparm`, serta `smbstatus --json`.
  Pemindaian direktori dan pembacaan checksum memakai `O_NOATIME`; isi Compose,
  environment container, password, dan token tidak dicetak atau diarsipkan.
- Setelah pengguna secara eksplisit mengizinkan tes autentikasi, satu
  `POST /api/auth/login` menghasilkan **HTTP 200** dan cookie `rast_session`.
  Dengan cookie tersebut, `GET /api/admin/storage/casaos` menghasilkan
  **HTTP 200**, `generatedAtMs = 1796413983865` (**02:53:03.865 WIB**).
  Respons langsung inilah yang dibandingkan secara terstruktur dengan host.
- Password dan cookie hanya digunakan di memori selama tes, tidak ditulis ke
  file, dokumen, commit, atau output tes. Cookie jar dibersihkan setelah tes.
  Tidak dilakukan bypass autentikasi, pengambilan sesi pengguna lain, perubahan
  akun, atau penggunaan kredensial untuk layanan lain. Efek autentikasi normal
  pada state sesi RAST berada dalam izin tes login; tidak ada reset database.
- Tidak dibuat file bukti baru atau penimpaan arsip deployment. Hasil tersanitasi
  dicatat di dokumen ini; hanya dua dokumen Phase 5 yang diedit. Pemeriksaan
  browser visual tambahan tidak dijalankan oleh agen; bukti dashboard berasal
  dari konfirmasi pengguna, bukan klaim inspeksi UI oleh agen.

### Mount dan kepemilikan: cocok dengan namespace yang dibaca endpoint

Endpoint membaca mount table **namespace proses `rast.service`**, bukan salinan
literal namespace shell host. Ground truth shell mempunyai **56 entri**,
sedangkan `/proc/2259205/mountinfo` mempunyai **72 entri**. Namespace berbeda
(`mnt:[4026531832]` vs `mnt:[4026532355]`): unit memakai `PrivateTmp=yes`,
`ProtectHome=yes`, `ProtectSystem=strict`, serta
`ReadWritePaths=/var/lib/rast /srv/rast`. Walaupun `PrivateMounts=no`, sandbox
systemd tetap membentuk namespace terpisah. Entri sandbox ini bukan disk baru
atau mount host yang diadopsi oleh RAST.

Perbandingan multiset `(mountPoint, source, filesystem)` atas respons langsung
memberi **72 lawan 72, missing = [], extra = []**. Mountinfo proses stabil
sebelum dan sesudah GET. Semua label `owner` cocok dengan aturan
`mount_owner` pada `src/host_storage/casaos.rs`: `/` dan `/boot/efi` adalah
`system`, direktori data/storage RAST adalah `rast`, dan mount lain yang tidak
dikenali tetap `unknown`. Label ini klasifikasi aplikasi, bukan UID pemilik
filesystem atau bukti adopsi.

| Klaim endpoint | Ground truth | Hasil |
|---|---|---|
| `/DATA`, `/DATA/AppData` ada dan berupa direktori | Keduanya direktori nyata, bukan symlink | Cocok; `detected=true`, kedua marker valid |
| `dataIsMount=false` | Tidak ada mountpoint tepat `/DATA` dalam kedua namespace; `df -PT` menempatkan `/DATA` dan AppData pada `/dev/sda2`, ext4, mount `/` | Cocok; jangan menyebut `/DATA` sebagai mount tersendiri |
| `/` → `/dev/sda2`, ext4; `/boot/efi` → `/dev/sda1`, vfat | Sama pada host dan namespace RAST | Cocok; owner `system` |
| `/mnt/hdd2_HDD-1` → `/dev/sdb1`, ext4 | Sama pada kedua namespace dan `df` | Cocok |
| Mount Google Drive di `/mnt/latifangren_google_drive_1784483483` | Sumber `latifangren_google_drive_1784483483:`, `fuse.rclone` | Cocok |
| `/run`, `/run/lock`, `/run/qemu`, `/run/snapd/ns` | tmpfs; `/run/snapd/ns` mempunyai root `/snapd/ns` | Cocok |
| 7 Docker network namespace dan 7 overlay Docker | Kedua namespace memiliki 7 `/run/docker/netns/*` dan 7 filesystem overlay | Cocok; keberadaan mount bukan pemeriksaan Docker API RAST |
| 7 snap squashfs | loop0–loop5: core24/2124, core24/2307, go/11382, go/11411, snapd/28254, snapd/28332; loop6: lxd/41505 | Cocok |
| `/run/openbot/doc`, `fuse.portal` | Ada pada namespace RAST; lokasi portal host tidak harus identik akibat sandbox | Cocok dalam namespace RAST |
| `/sys`, `/proc`, submount dan perangkat virtual | Seluruh entri tercakup dalam perbandingan 72 tuple, termasuk `/dev/pts`, `/dev/shm`, `/dev/mqueue`, `/dev/hugepages` | Cocok |
| `/home`, `/root`, `/run/credentials`, `/run/systemd/incoming`, `/run/user`, `/usr/lib/modules` | Mount sandbox/tmpfs pada namespace RAST, tidak seluruhnya mount literal namespace shell | Cocok dalam namespace RAST; batas visibilitas host dicatat |
| `/srv/rast`, `/var/lib/rast` → `/dev/sda2`, ext4, owner `rast` | Bind writable sandbox untuk dua path konfigurasi RAST; pada shell keduanya berada di `/` | Cocok; bukan dua disk baru dan bukan adoption |
| `/tmp`, `/var/tmp` → `/dev/sda2`, ext4 | Private tmp systemd untuk RAST | Cocok dalam namespace RAST |

SHA-256 mountinfo saat observasi:

- Host: `c0a3e9c54042e6667b8bb66529b0c006b633b0a605fb5fff93b5b8de0332a822`.
- Proses RAST: `b78632335ce3e4e9a4d2bfb843164e390b663f3549f188ac70ce60c0679a838c`.

### AppData: 20 dari 20 direktori cocok

`appdataPath=/DATA/AppData`, `appdataReadable=true`, `appdataError=null` cocok
dengan pembacaan direktori yang berhasil. Seluruh nama, jumlah anak langsung
(`entries`), dan flag `nativeAdoptionSource` cocok. `entries` bukan jumlah file
rekursif, dan direktori AppData bukan daftar container yang sedang berjalan.

| Aplikasi | entries: endpoint = host | nativeAdoptionSource | mappingError |
|---|---|---|---|
| 9router-go | 1 | true | N |
| alist | 1 | true | N |
| anaconda3 | 1 | true | N |
| bazarr | 1 | false | null |
| big-bear-dockhand | 1 | true | N |
| big-bear-seerr | 1 | false | null |
| blinko | 2 | true | N |
| casaos-cloudflared | 1 | false | null |
| config | 10 | false | null |
| crawl4ai | 3 | false | null |
| gopeed | 1 | true | N |
| jellyfin | 1 | false | null |
| multica | 2 | true | N |
| n8n | 5 | false | null |
| obsidian | 1 | true | N |
| prowlarr | 1 | true | N |
| pycharm | 1 | false | null |
| qbittorrent | 1 | false | null |
| radarr | 1 | false | null |
| sonarr | 1 | false | null |

Semua 20 app mempunyai `compose=null`, `mapping=null`, `mappingSkipped=false`.
Tidak ada file Compose kandidat (`docker-compose.yml`, `docker-compose.yaml`,
`compose.yml`, `compose.yaml`) langsung di direktori AppData aplikasi.
Compose native adalah sumber terpisah di `/var/lib/casaos/apps/<app>/docker-compose.yml`;
`compose=null` di AppData tidak berarti Compose native tidak ada.

**N** adalah error identik pada sembilan aplikasi native:

```text
unavailable: cannot read native CasaOS configuration; check that the RAST storage helper is up to date and running
```

Sembilan file native tersebut benar-benar ada dan bisa dibaca sebagai root.
Metadata/checksum diperiksa tanpa mencetak YAML atau environment/secret:
`9router-go` mode `0664`, `multica` mode `0644`, tujuh lainnya mode `0600`.
Sebaliknya, socket storage helper yang sebenarnya
**`/run/rast-storage/helper.sock` tidak ada**, baik pada host maupun root proses
RAST; tidak ada listener di path itu, tidak ada override
`RAST_STORAGE_HELPER_SOCKET`, dan proses `rast` yang hidup hanya `rast serve`.
Daftar unit hanya memuat `rast.service` dan `rast-terminal.service`. Jadi
kegagalan mapping konsisten dengan helper yang tidak berjalan/tersedia, bukan
dengan hilangnya sembilan file konfigurasi native. Socket ini **berbeda** dari
Docker worker `/run/rast/worker.sock`, yang juga tidak ada.

`mappingSkipped=false` tidak berarti mapping berhasil: pada sembilan app
terjadi percobaan yang gagal dan menghasilkan `mappingError`; sebelas app
non-native tanpa Compose tidak mempunyai mapping dan error-nya null.
Mengaktifkan/menyiapkan helper memerlukan otorisasi perubahan tersendiri; tidak
dilakukan dalam audit ini. Uji adopsi native tetap belum boleh diklaim lolos.

### Docker dan Compose: ground truth tersedia, integrasi RAST nonaktif

Docker daemon host aktif. Ada **12 container: 7 running, 5 exited**. Tabel
berikut berasal dari inspect metadata/label, bukan environment container.

| Container | ID pendek | Status | Compose project / service |
|---|---|---|---|
| 9router-go | 4c56ef3ce482 | exited | 9router-go / 9router-go |
| alist | 776c47b44de2 | running | alist / alist |
| cloudflared | 4170a2b9bca2 | running | cloudflared / cloudflared |
| dockhand | d69f3c74300b | running | big-bear-dockhand / app |
| earnapp | db7403dd77fa | running | Tidak ada label Compose |
| earnapp1 | 71fd739865c5 | exited | Tidak ada label Compose |
| hgi-manager | dd98263395a1 | exited | hgi-manager / hgi-manager |
| honeygain-1 | a86abf5418e7 | running | honeygain / honeygain |
| honeygain-pot | 63a2801c0a79 | running | honeygain / honeygain-pot |
| obsidian | d22b7385e8cb | exited | obsidian / obsidian |
| omniroute_old-omniroute_old-1 | 3793e39958d2 | exited | omniroute_old / omniroute_old |
| webdav | e30a523efbdd | running | webdav / webdav |

Label Compose menunjuk `/var/lib/casaos/apps/<direktori>/docker-compose.yml`
untuk `9router-go`, `alist`, `big-bear-dockhand`, `cloudflared`, `hgi-manager`,
`honeygain`, `obsidian`, `omniroute`, dan `webdav`. Nama direktori konfigurasi
`omniroute` berbeda dari project `omniroute_old`; label ini dicatat apa adanya.
Tidak ada alasan menyamakan 20 direktori AppData dengan 12 container atau 7
container berjalan, maupun menganggap beda nama `cloudflared` dan
`casaos-cloudflared` otomatis sebagai kesalahan mapping.

- `dockerAvailable=false` dan alasan persis
  `Docker integration is disabled (RAST_DOCKER_ENABLED=false)` sesuai
  `/etc/rast/rast.toml`: **`docker_enabled = false`**. Tidak ditemukan override
  `RAST_DOCKER_ENABLED` pada environment proses; pesan itu menyebut nama env
  sebagai opsi konfigurasi, bukan bukti adanya variabel env bernilai false.
- Ini status **integrasi RAST**, bukan klaim bahwa daemon Docker mati. Daemon
  aktif dan tujuh container benar-benar running. Endpoint tidak menyediakan
  inventaris runtime/mapping yang dapat dicocokkan pada konfigurasi sekarang.
- `portConflicts=[]` teramati, tetapi **bukan bukti tidak ada konflik port**:
  mapping native gagal dan integrasi Docker nonaktif. Validasi runtime, ports,
  dan mapping container melalui RAST masih terbuka.
- `imports=[]` dan `adoptedMounts=[]` cocok dengan SQLite `mode=ro` /
  `query_only=ON`: masing-masing **0 row** pada `casaos_app_imports` dan
  `managed_mounts`. Tidak ada tabel autentikasi/kredensial yang dibaca untuk
  perbandingan ini.

### SMB: inventaris read-only, bukan tes akses klien

`smbd` dan `nmbd` aktif/running dengan PID `1727973` dan `1728121`.
`testparm --suppress-prompt --verbose` sukses (exit 0). Enam share efektif
berikut semuanya melaporkan `read only = No` dan `guest ok = Yes`:

| Share | Path konfigurasi |
|---|---|
| hdd2_HDD | `/mnt/hdd2_HDD` |
| mnt | `/mnt` |
| latifangren_google_drive_1784483483 | `/mnt/latifangren_google_drive_1784483483` |
| hdd2_HDD-1 | `/mnt/hdd2_HDD-1` |
| magpie | `/mnt/hdd2_HDD-1/magpie` |
| ubuntu | `/home/ubuntu` |

`smbstatus --json` sukses dan melaporkan **0 sesi, 0 koneksi share aktif** pada
waktu pengamatan. Share terkonfigurasi tidak berarti sedang dipakai atau
sudah diuji aksesnya. Tidak dilakukan login SMB, probe akses klien, edit,
reload Samba, atau impor share. Respons `GET /api/admin/storage/casaos` tidak
memuat daftar share SMB; pencocokan SMB melalui endpoint lain di luar tes ini.

### Kontrol non-interferensi dan keputusan checklist

Pemeriksaan read-only pada **02:53:48 WIB** membandingkan keadaan host dengan
`/var/backups/rast-deploy-20261205T012000+0700/after.json` (baseline 01:36 WIB),
tanpa menimpa file bukti tersebut. Semua hasil berikut true:

- Layanan yang dipantau, termasuk RAST: PID, ActiveState, SubState, dan waktu
  start identik; tidak ada restart. PID RAST tetap `2259205`.
- Semua container: ID, status, waktu start, restart count/policy, bind mounts,
  serta port mapping identik.
- Mountinfo namespace host identik.
- Hash konfigurasi RAST, CasaOS, dan Samba identik.
- Nama top-level AppData identik. Ini bukan verifikasi byte-for-byte seluruh
  isi AppData yang tetap dapat ditulis normal oleh aplikasi berjalan.

Item **validasi live read-only dicentang dengan batas eksplisit**: login dan
GET audit berhasil; 72 mount namespace RAST, 20 direktori AppData, serta
metadata impor/adopsi cocok. Tidak ada mismatch data pada bagian tersebut.
Sembilan kegagalan mapping native adalah keterbatasan helper; inventaris dan
konflik runtime Docker belum tervalidasi melalui RAST. Tidak ada perbaikan
konfigurasi atau pengaktifan helper/Docker yang dilakukan. Uji adopsi native,
handover, autostart, impor/akses SMB, reboot host, dan penghapusan CasaOS tetap
terbuka dan memerlukan langkah/otorisasi berikutnya.

## Analisis arsitektur dan rencana integrasi Docker (pre-aktivasi) — 5 Desember 2026

> Rencana awal/historis. Eksekusi 03:55 WIB berhenti pada Langkah 7 dan
> telah di-rollback. Kriteria `dockerReason=null` tidak sesuai implementasi.
> Pengguna kemudian menyetujui retry dengan reason sukses yang tepat pada
> 04:18 WIB; retry 04:24 WIB justru berhenti sebelum aktivasi karena selisih
> baseline container/image. Ikuti laporan retry terbaru di bawah, bukan gate
> null pada tabel historis ini. Koreksi startup sandbox juga dicatat di bawah.

Sesuai arahan analisis sebelum aktivasi, dilakukan audit kode sumber mendalam
dan verifikasi konfigurasi host untuk memetakan bagaimana integrasi Docker pada
fork RAST dirancang, bagaimana kondisi aktual host, bagaimana interaksi dan
risiko terhadap container CasaOS pada daemon yang dipakai bersama (*shared daemon*),
serta menyusun rencana integrasi bertahap yang konkret.

**PENTING: Seluruh langkah pada bagian ini adalah analisis dan perencanaan murni.
Tidak ada perubahan konfigurasi, instalasi layanan, manipulasi user/grup,
restart service, atau mutasi Docker yang dieksekusi pada host.**

### 1. Rancangan arsitektur integrasi Docker pada fork RAST

Pemeriksaan kode sumber (`deploy/rast-worker.service`, `src/config.rs`,
`src/docker/mod.rs`, `src/docker/protocol.rs`, `src/worker/mod.rs`,
`src/worker/sandbox.rs`, `src/api/docker.rs`, `src/api/casaos_store/adoption.rs`,
dan `src/main.rs:doctor`) mengonfirmasi prinsip desain berikut:

1. **Pemisahan hak akses (*privilege separation*):**
   - Proses web utama (`rast.service`, user `rast:rast`, UID `996`) berjalan di
     bawah pengamanan ketat systemd (`ProtectSystem=strict`, `ProtectHome=yes`,
     `PrivateTmp=yes`) dan **tidak memiliki akses langsung** ke `/var/run/docker.sock`.
     User `rast` bukan anggota grup `docker`.
   - Seluruh operasi Docker didelegasikan ke proses pembantu istimewa (*privileged worker*),
     yaitu `rast-worker.service`.
   - Unit worker berjalan dengan `User=rast-worker`, `Group=rast`, dan
     `SupplementaryGroups=docker`. Biner yang dieksekusi adalah `/usr/local/bin/rast worker`.
2. **Komunikasi IPC dan kontrol akses socket:**
   - Komunikasi antara `rast.service` dan `rast-worker.service` menggunakan Unix
     domain stream socket di `/run/rast/worker.sock`.
   - Direktori runtime `/run/rast` dikelola systemd dengan `RuntimeDirectoryMode=0750`
     dan kepemilikan grup `rast`. Socket dibuat dengan izin `0660` milik `rast-worker:rast`.
   - Autentikasi koneksi ditegakkan di kernel Linux menggunakan *peer credentials*
     (`SO_PEERCRED`). Worker membaca variabel lingkungan `RAST_WORKER_ALLOWED_UID`
     (diatur via drop-in systemd `20-peer-uid.conf`) dan langsung menolak koneksi
     apabila UID pemanggil tidak cocok dengan UID user `rast` (`996`).
3. **Konfigurasi dan environment:**
   - Fitur Docker dikontrol oleh boolean `docker_enabled` di `/etc/rast/rast.toml`
     (default `false`) dan dapat dioverride oleh variabel lingkungan `RAST_DOCKER_ENABLED`.
   - Lokasi socket worker ditentukan oleh `worker_socket` di `rast.toml` (default
     `/run/rast/worker.sock`) dan dapat dioverride oleh `RAST_WORKER_SOCKET`.
4. **Verifikasi worker oleh server dan batas `rast doctor`:**
   - Server memverifikasi ketersediaan worker melalui `DockerManager::refresh_status()`
     dan `probe_status()` dengan mengirimkan pesan `WorkerOp::Version`.
   - Respons memvalidasi versi biner worker (`rastVersion`) terhadap versi server
     (`crate::VERSION`), mendeteksi status usang (`workerOutdated`), dan membaca
     versi engine Docker.
   - Perintah `rast doctor` memeriksa apakah `rast-worker.service` aktif dan
     socket `/run/rast/worker.sock` merespons.
   - **Perhatian operasional:** `rast doctor` **bukan perintah read-only**.
     Implementasinya menulis probe uji `.doctor-probe` ke direktori data dan
     menjalankan inisialisasi database `db::init` (yang memicu migrasi skema SQLite).
     Selain itu, exit code `rast doctor` saja tidak cukup sebagai acceptance gate
     karena versi numerik upstream dan fork sama-sama `0.11.0`; verifikasi worker
     harus membaca payload status secara eksplisit dan memverifikasi checksum biner.
5. **Diferensiasi tegas terhadap Storage Helper:**
   - `rast-worker.service` (Docker worker, `/run/rast/worker.sock`) adalah komponen
     yang sepenuhnya terpisah dari storage helper (`/run/rast-storage/helper.sock`).
   - Mengaktifkan Docker worker **tidak menyelesaikan** sembilan kegagalan mapping
     native CasaOS yang tercatat pada audit live sebelumnya; konfigurasi native
     tersebut membutuhkan storage helper berhak akses root untuk membaca file
     konfigurasi CasaOS di `/var/lib/casaos/apps/`.

### 2. Kondisi aktual host (ground truth 5 Desember 2026)

Observasi read-only pada host mengonfirmasi keadaan berikut:

| Parameter | Kondisi Teramati | Keterangan |
|---|---|---|
| Konfigurasi `/etc/rast/rast.toml` | `docker_enabled = false` | Tidak ada override `RAST_DOCKER_ENABLED` pada proses RAST live (PID `2259205`). |
| Status unit `rast-worker.service` | `LoadState=not-found` | Berkas unit belum dipasang di systemd host. |
| Akun `rast-worker` | Tidak ada | Belum terdaftar di `/etc/passwd` atau `/etc/shadow`. |
| Socket `/run/rast/worker.sock` | Tidak ada | Direktori `/run/rast` belum dibuat. |
| User `rast` | UID `996`, GID `996` | Bukan anggota grup `docker`; tidak memiliki hak akses Docker host. |
| Socket Docker host | `/var/run/docker.sock` | Mode `0660`, kepemilikan `root:docker`. |
| Daemon Docker | Docker 29.10.1, PID `2385` | Aktif normal, Docker Compose `v5.8.1`. |
| Container aktif | 12 terdaftar, 7 running | Container berjalan: `alist`, `cloudflared`, `dockhand`, `earnapp`, `honeygain-1`, `honeygain-pot`, `webdav`. |
| Metadata aplikasi RAST | `apps = 0`, `app_deployments = 0` | Belum ada aplikasi atau deployment yang dikelola RAST. |
| Direktori data `/var/lib/rast/apps` | Ada, kosong | Mode `0775`, kepemilikan `rast:rast`. |

### 3. Analisis interaksi dan risiko coexistence pada shared Docker daemon

Host ini menjalankan container CasaOS aktif pada daemon Docker yang sama. Docker daemon
tidak memiliki mekanisme isolasi multi-tenant bawaan pada level socket: setiap entitas
yang memiliki akses ke daemon memiliki kewenangan administratif setara root terhadap
semua objek di daemon tersebut.

Hasil audit mendalam terhadap kode sumber mengungkap temuan penting terkait batas
keamanan dan proteksi:

#### A. Proteksi terisolasi yang terkonfirmasi (aman)
1. **Scoping direktori aplikasi dan Compose project:**
   - RAST membatasi path aplikasi di bawah `<data_dir>/apps/<slug>` (canonical path).
   - Project Compose default diberi prefix `rast-<slug>`.
   - Validasi protokol (`src/docker/protocol.rs`) membatasi format slug (hanya karakter
     lowercase alfanumerik dan tanda hubung) dan memastikan file Compose valid
     tanpa symlink keluar dari root aplikasi.
2. **Proteksi aplikasi adopsi CasaOS (*registration-only*):**
   - Proses adopsi (`/api/casaos/store/adopt`) memvalidasi deployment identity secara
     ketat (mencocokkan nama project Compose, direktori kerja, path konfigurasi,
     layanan yang berjalan, dan menolak container one-off).
   - Setelah tervalidasi, adopsi hanya mencatat metadata aplikasi di database RAST
     dengan flag `adopted_from_casaos: true` dan `start: false`. **Tidak ada deployment
     atau restart container yang dipicu saat adopsi.**
   - Aplikasi yang diadopsi dari CasaOS **diblokir dari operasi lifecycle RAST**
     melalui fungsi `ensure_lifecycle_allowed` (`src/api/apps.rs`), baik sebelum job
     dimasukkan ke antrean maupun saat eksekusi worker.
   - Penghapusan aplikasi adopsi di RAST Store hanya melepaskan registrasi (*detach*),
     tanpa memanggil `docker compose down` atau menghapus data aplikasi.
3. **Reconcile dan watcher pasif:**
   - Background loop `reconcile` (`src/docker/reconcile.rs`) dan event watcher
     (`src/docker/watch.rs`) bersifat pasif: hanya membaca inventaris container dan
     menangkap event Docker untuk menyinkronkan status ke cache internal. Mereka
     tidak memaksakan *desired state* dan tidak menghentikan container asing.
   - Job antrean lama yang berstatus `pending` atau `running` ditandai gagal saat
     startup server, bukan dijalankan ulang secara otomatis.

#### B. Risiko dan non-guarantees terhadap container CasaOS (perlu mitigasi ketat)
1. **Endpoint API Docker generik tidak dibatasi kepemilikan RAST:**
   - Endpoint `/api/docker/containers/*` (`src/api/docker.rs`) menerima ID container
     heksadesimal arbitrer. Worker menerima ID tersebut dan mengeksekusi perintah
     Docker CLI (`start`, `stop`, `restart`, `rm --force`).
   - Meskipun ada validasi konfirmasi nama di API, **worker tidak membatasi eksekusi
     hanya pada container berlabel RAST**. Jika operator atau skrip memanggil operasi
     lifecycle pada ID container CasaOS melalui API generik ini, container CasaOS
     akan langsung terhenti atau terhapus.
2. **Container Exec / Web Terminal:**
   - Worker mengizinkan interaksi terminal (`docker exec -it`) ke container apa pun
     yang berstatus running, asalkan lolos kebijakan bahaya (*dangerous container policy*
     seperti privileged mode, host PID/IPC, atau bind mount sensitif).
   - Kebijakan ini **tidak memeriksa kepemilikan RAST atau status adopsi CasaOS**.
     Sesi exec ke container CasaOS dapat membuka akses shell ke dalam container dan
     memungkinkan modifikasi data aplikasi CasaOS.
3. **Manajemen Image dan Prune bersifat global (host-wide):**
   - Operasi `docker image prune` yang dipicu via RAST mengeksekusi `docker image prune --force`
     secara host-wide tanpa batasan label RAST.
   - Hal ini dapat menghapus layer image dangling atau cache yang dibutuhkan CasaOS
     untuk rollback atau restart aplikasi CasaOS.
4. **Manajemen Volume:**
   - Endpoint penghapusan volume menerima nama volume apa pun dan worker mengeksekusi
     `docker volume rm -- <name>` tanpa verifikasi kepemilikan label RAST.
5. **Subsistem Terminal Sandbox Worker memicu mutasi otomatis saat startup:**
   - Begitu `rast-worker.service` dijalankan, subsistem sandbox terminal
     (`src/worker/sandbox.rs`) otomatis aktif tanpa terpengaruh oleh flag `docker_enabled` server.
   - Subsistem ini langsung memicu *prewarm* (membangun image `rast-shell:<spec>`
     jika belum ada dan membersihkan tag usang pada repositori `rast-shell`) serta
     menjalankan *reaper* setiap 60 detik yang melakukan force-remove (`rm -f`)
     terhadap container dengan label `rast.shell=1` dan prefix nama `rast-shell-`.
   - Meskipun aksi ini dibatasi oleh label dan prefix khusus RAST sehingga tidak
     menghapus container CasaOS, aktivitas ini menghasilkan beban build, I/O disk,
     dan pemanggilan API Docker otomatis pada daemon host begitu worker menyala.

#### C. Guardrail coexistence yang wajib ditaati
- Dilarang keras mengeksekusi aksi lifecycle (stop, restart, remove) pada container
  selain yang memiliki label/prefix `rast-`.
- Dilarang keras menjalankan perintah prune global (`docker image prune`, `docker volume prune`)
  selama masa coexistence.
- Semua aplikasi CasaOS wajib diperlakukan dengan mode *registration-only*; tidak ada
  cutover lifecycle sebelum verifikasi menyeluruh.
- Akses ke worker socket harus diisolasi ketat hanya untuk UID user `rast` (`996`).

---

### 4. Rencana integrasi konkret bertahap (perencanaan saja — belum dieksekusi)

Berikut adalah rencana teknis bertahap untuk mengaktifkan integrasi Docker secara
aman jika otorisasi aktivasi telah diberikan di masa mendatang:

#### Komponen yang harus disiapkan:
1. Akun sistem `rast-worker` (system user tanpa login shell, grup primer `rast`,
   grup sekunder `docker`).
2. Unit systemd `/etc/systemd/system/rast-worker.service` (disalin dari
   `deploy/rast-worker.service` checkout repositori fork yang sudah terpasang).
3. Drop-in systemd `/etc/systemd/system/rast-worker.service.d/20-peer-uid.conf`
   yang mengonfigurasi `Environment=RAST_WORKER_ALLOWED_UID=996`.
4. File konfigurasi `/etc/rast/rast.toml` dengan `docker_enabled = true`.

#### Urutan langkah dan cara verifikasi:

| Langkah | Aksi Teknis | Verifikasi & Kriteria Lolos |
|---|---|---|
| **Langkah 1: Pengambilan Baseline Pra-Aktivasi** | Jalankan audit read-only keadaan host: status layanan, daftar 12 container Docker (PID, start time, ports), mountinfo, dan hash konfigurasi. | Baseline tersimpan rapi; konfirmasi tidak ada anomali pada container CasaOS yang sedang berjalan. |
| **Langkah 2: Pembuatan Akun & Grup Worker** | Buat user sistem: `sudo useradd -r -s /usr/sbin/nologin -g rast -G docker -d /var/lib/rast rast-worker`. | Periksa `id rast-worker` -> pastikan UID terbuat, grup primer `rast`, dan anggota grup `docker`. Pastikan user `rast` **tetap tidak** dimasukkan ke grup `docker`. |
| **Langkah 3: Pemasangan Unit & Drop-in UID** | Pasang file unit `rast-worker.service` ke `/etc/systemd/system/` dan buat drop-in `20-peer-uid.conf` berisi `Environment=RAST_WORKER_ALLOWED_UID=996`. Muat ulang systemd: `sudo systemctl daemon-reload`. | `systemctl show rast-worker.service -p FragmentPath -p Environment` menampilkan konfigurasi unit dan UID `996` dengan benar. |
| **Langkah 4: Startup Terisolasi Worker (Server Tetap Disabled)** | Nyalakan worker secara mandiri: `sudo systemctl start rast-worker.service`. Jangan ubah `docker_enabled` di server terlebih dahulu. | 1. `systemctl is-active rast-worker.service` -> `active`.<br>2. Socket `/run/rast/worker.sock` terbentuk dengan mode `0660` milik `rast-worker:rast`.<br>3. Checksum `/proc/<pid>/exe` cocok dengan `/usr/local/bin/rast` fork.<br>4. Docker daemon dan 7 container CasaOS tetap berjalan tanpa restart (PID dan uptime tidak berubah). |
| **Langkah 5: Uji Koneksi & Handshake Socket** | Lakukan pengujian read-only lokal pada socket `/run/rast/worker.sock` (sebagai user `rast`) menggunakan frame `WorkerOp::Version`. | Worker mengembalikan payload JSON versi dengan `rastVersion` cocok, tanpa error penolakan UID. Uji negatif: koneksi dari UID lain (misal `nobody`) langsung ditutup oleh worker. |
| **Langkah 6: Aktivasi Integrasi pada Server RAST** | Perbarui `/etc/rast/rast.toml` dengan `docker_enabled = true`. Restart **hanya** `rast.service`: `sudo systemctl restart rast.service`. | 1. `rast.service` aktif dan mendengarkan port 8720.<br>2. Endpoint `/healthz` mengembalikan `ok`.<br>3. Log journal `rast.service` mencatat inisialisasi Docker manager sukses tanpa error koneksi socket. |
| **Langkah 7: Verifikasi Status API & Non-Interferensi** | Login, lalu panggil `GET /api/admin/storage/casaos`. Simpan body lengkap serta nilai setiap field tanpa cookie/kredensial; observasi minimal 70 detik setelah gate. | 1. **Gate dikoreksi dan disetujui pengguna:** `dockerAvailable=true` DAN `dockerReason="docker worker is reachable"` (bukan `null`).<br>2. Jangan mensyaratkan `containerCount` yang bukan bagian schema laporan; bandingkan inventaris Docker langsung.<br>3. **Kritis:** Semua 7 container CasaOS running (`alist`, `cloudflared`, `dockhand`, `earnapp`, `honeygain-1`, `honeygain-pot`, `webdav`) mempertahankan PID, StartedAt, dan RestartCount identik; uptime meningkat normal tanpa reset. |
| **Langkah 8: Prosedur Rollback Instan (Jika Ada Anomali)** | Jika terjadi error koneksi, degradasi performa, atau gangguan pada container host: kembalikan `docker_enabled = false` di `rast.toml`, restart `rast.service`, lalu hentikan worker: `sudo systemctl stop rast-worker.service`. | Status Docker RAST kembali nonaktif; container CasaOS tetap aman dan tidak terpengaruh. |

**Status Keputusan:** Seluruh rancangan arsitektur, inventarisasi host, analisis
risiko *shared daemon*, dan rencana kerja bertahap telah tuntas didokumentasikan.
Sesuai instruksi, **tidak ada eksekusi instalasi atau pengaktifan layanan yang
dilakukan pada sesi ini**.

## Percobaan integrasi Docker live dan rollback — 5 Desember 2026

**Status akhir: aktivasi TIDAK diluluskan; rollback selesai.** Pengguna mengizinkan
eksekusi Langkah 1–7 dengan rollback wajib jika gate gagal. Login API berhasil,
Langkah 1–6 lolos, tetapi syarat gabungan pada Langkah 7 gagal. Tidak ada retry
aktivasi, perubahan kode produk, penyesuaian diam-diam terhadap acceptance gate,
atau eksekusi storage helper. Seluruh waktu berikut dalam WIB.

### Pelaksanaan dan hasil tiap gate

Sumber unit adalah checkout `dev-rastplus` pada `5311e34`; biner live tetap hasil
build fork sebelumnya dengan SHA-256
`f6564494a86f72c8db42b77bef9349a276a9e0d7a85ccb9e3c46d6db369a689d`.
Harness operasional tanpa kredensial tersimpan:
`/tmp/rast-docker-integration-20261205.py`. Kredensial diberikan lewat stdin,
digunakan untuk login pada awal tes, lalu dilepas dari objek input. Cookie
sesi tetap di memori proses untuk GET Langkah 7, tidak dicetak/disimpan, dan
dibersihkan saat proses berakhir. Tidak ada bypass autentikasi.

| Tahap / waktu | Hasil dan verifikasi sebelum tahap berikutnya |
|---|---|
| Login pra-tahap, 03:55:55 | HTTP 200 dan cookie sesi diterima di memori; GET audit pra-aktivasi berhasil dan melaporkan Docker belum tersedia. |
| **1 — Baseline, 03:55:55** | **PASS.** 12 container terdaftar, tepat 7 running sesuai daftar yang disetujui. Baseline mencakup PID/waktu start/restart count layanan, ID/status/PID/waktu start/restart policy/ports/mounts container, mountinfo host, hash konfigurasi RAST/CasaOS/Samba/fstab, nama top-level AppData, dan inventaris image. Tidak ada collision nama/project `rast-*`, label sandbox yang diuji, atau repository image `rast-shell`. RAM tersedia 3559 MiB, load1 0.335, memory full PSI avg10 0.0. Tidak ada Cargo/rustc/QEMU teramati pada preflight. |
| **2 — Akun, 03:55:56** | **PASS.** Dibuat `rast-worker`, UID **994**, primary group `rast` (**GID 986**), supplementary group `docker`, shell `/usr/sbin/nologin`, tanpa membuat home baru. User web `rast` tetap UID **996**, primary group `rast`/GID **986**, tanpa grup Docker. Pemeriksaan layanan lain, seluruh container, mountinfo, konfigurasi, dan nama AppData identik baseline. Angka GID 996 pada tabel analisis awal dikoreksi oleh pengukuran ini; UID peer yang dipin tetap 996. |
| **3 — Unit, 03:55:56** | **PASS.** Dipasang `/etc/systemd/system/rast-worker.service`, byte-identik dengan `deploy/rast-worker.service`, serta drop-in `20-peer-uid.conf` berisi section `[Service]` dan `RAST_WORKER_ALLOWED_UID=996`. `systemd-analyze verify` lolos; `daemon-reload` dilakukan. Unit loaded, User/Group/SupplementaryGroups benar, `NeedDaemonReload=no`. Tidak dilakukan enable-at-boot. Semua invariant host tetap cocok. |
| **4 — Startup worker, 03:55:57** | **PASS.** Worker active/running, PID **2333734**, NRestarts **0**. Socket `/run/rast/worker.sock` adalah socket native mode **0660**, owner **rast-worker:rast**. SHA executable proses cocok dengan biner fork live. Environment efektif mengunci peer UID 996 dan grup socket `rast`. Flag Docker server masih **false**. Tidak ada warning/error journal startup worker. Docker dan container CasaOS tidak direstart; semua invariant cocok. |
| **5 — Handshake, 03:55:57** | **PASS.** Frame JSON-lines `op=version` dikirim sebagai UID `rast`; respons `ok=true`, `protocolVersion=1`, `rastVersion=0.11.0`, engine `29.10.1`. Uji negatif sebagai UID `nobody` (65534), dengan primary group `rast` hanya untuk proses uji agar dapat mencapai socket, mendapat penutupan/reset koneksi tanpa respons sukses. Ini menguji peer-UID, bukan sekadar kegagalan permission direktori. Membership akun permanen tidak diubah oleh uji ini. Semua invariant host tetap cocok. |
| **6 — Aktivasi server, 03:55:58** | **PASS.** Hanya nilai boolean `docker_enabled` diubah ke true, lalu hanya `rast.service` direstart. RAST PID **2333923**, NRestarts **0**, active/running, executable/hash tetap cocok, listener `192.168.100.40:8720`, `/healthz=ok`, tanpa override env Docker dan tanpa warning/error journal restart. Worker tetap hidup. Semua layanan lain, container, mountinfo, AppData, dan hash konfigurasi selain flag RAST cocok baseline. |
| **7 — GET terautentikasi, 03:55:58** | **FAIL pada acceptance gate tertulis.** Request berhasil HTTP 200 menggunakan cookie di memori, tetapi pasangan syarat `dockerAvailable=true` **dan** `dockerReason=null` tidak terpenuhi. Harness segera masuk rollback; tahap observasi 70 detik setelah gate ini **tidak dijalankan**. Tidak diklaim bahwa integrasi lulus atau bahwa masalahnya pasti koneksi Docker. |
| **8 — Rollback, 03:55:58** | **PASS untuk pemulihan yang diminta.** Flag dikembalikan false, `rast.service` direstart, kemudian `rast-worker.service` dihentikan. RAST active/running PID **2334003**; worker inactive/MainPID 0. Seluruh hash konfigurasi, termasuk RAST, kembali identik baseline. |

### Error persis dan ketidaksesuaian acceptance gate

Error yang direkam harness:

```text
CasaOS audit does not report Docker available with null reason
```

Pemeriksaan sumber **sesudah rollback**, tanpa menjalankan ulang integrasi,
menemukan bahwa rencana awal mengandung acceptance criterion yang keliru:

- `src/docker/mod.rs:164–184`: jika probe versi berhasil dan worker tidak usang,
  hasilnya `available=true`, tetapi `reason` berisi pesan sukses
  **`docker worker is reachable`**, bukan null.
- `src/host_storage/casaos.rs:758–767,903–904` meneruskan `available` dan string
  `reason` tersebut ke `dockerAvailable` dan `dockerReason` pada laporan.
- Oleh karena itu, jalur sukses normal kode saat ini pun tidak memenuhi
  `dockerReason=null`. Ini adalah cacat kriteria rencana/verifikasi sebelumnya,
  bukan bukti tersendiri bahwa worker atau daemon gagal.

**Batas bukti:** harness hanya merekam hasil evaluasi pasangan syarat dan error
di atas, bukan nilai per-field atau body respons Langkah 7. Jadi pesan sukses
yang ditemukan di kode tidak disajikan sebagai kutipan respons live yang
tersimpan. Tidak dilakukan login ulang, aktivasi ulang, atau perbaikan produk
untuk merekonstruksi respons setelah aturan berhenti terpicu.

Usulan untuk percobaan berikutnya, **belum disetujui/dijalankan**: sepakati gate
yang mengikuti kontrak aktual (`dockerAvailable=true`, worker reachable, versi
sesuai/tidak outdated, dan reason sukses yang diharapkan), atau otorisasi
perubahan kontrak API bila reason harus null. Verifikasi raw field nonrahasia
harus direkam terpisah sebelum mengevaluasi gate. Jangan mengendurkan syarat
tersebut secara retrospektif untuk meluluskan percobaan ini.

### Hasil read-only setelah rollback dan state yang tersisa

Perbandingan akhir terhadap baseline memberi seluruh hasil **true**:

- Layanan lain, termasuk Docker/CasaOS/Samba/rast-terminal: PID, state, waktu
  start dan restart count tidak berubah. Docker tetap PID **2385**.
- Seluruh 12 container: ID, status, PID, StartedAt, RestartCount/restart policy,
  bind mounts, dan ports identik. Ketujuh container `alist`, `cloudflared`,
  `dockhand`, `earnapp`, `honeygain-1`, `honeygain-pot`, dan `webdav` tetap running.
  Uptime secara alami bertambah karena waktu berlalu; yang tidak berubah
  adalah waktu start dan restart count, sehingga uptime tidak ter-reset.
- Mountinfo host, inventaris image, semua hash konfigurasi, dan nama top-level
  `/DATA/AppData` identik. Pemeriksaan nama AppData bukan checksum seluruh data
  aplikasi yang tetap dapat ditulis normal oleh workload berjalan.
- `/healthz` kembali `ok`; RAM tersedia pada pengambilan bukti pascarollback
  **3661 MiB**. Tidak teramati pelanggaran ambang memori/pressure selama tes
  singkat ini; ini bukan uji performa/soak jangka panjang.

**State akhir:** `docker_enabled=false`; worker **stopped dan disabled**, socket
worker sudah tidak ada. Akun `rast-worker` beserta grup yang diizinkan, unit,
dan drop-in **tetap terpasang**; rollback yang disetujui tidak mencakup
penghapusan akun/unit. User web tidak menjadi anggota Docker. Biner/database
tidak di-reset atau dipulihkan, dan storage helper tidak dipasang/dijalankan.
Tidak ada perintah Compose lifecycle, container exec, image build/prune/remove,
volume prune/remove, perubahan `/DATA`, mount, Samba, atau restart Docker/CasaOS.

Bukti privat root-only (direktori mode 0700):
`/var/backups/rast-docker-integration-20261205T035555+0700/` berisi
`baseline.json`, `result.json`, `after-rollback.json`, dan
`post-rollback-checks.json`; tidak berisi kredensial, cookie, atau body login.
SHA-256 `result.json`:
`c3dd45a320ec37a510160d1a4406addfe9c20cdbf1a70a9132fc7cef8178fd1d`;
SHA-256 `post-rollback-checks.json`:
`dbf08630aff53eeb4467cc527ae3e46b74d6e59d95df183f9ee64c118473c216`.
Rollback flag/service ini hanya menghentikan integrasi; bukan mekanisme undo
untuk mutasi Docker atau pemulihan data yang sudah terhapus. Pada percobaan
ini tidak ditemukan perubahan objek/data yang perlu dipulihkan.

### Koreksi dokumentasi startup sandbox dari pemeriksaan ulang sumber

Analisis awal terlalu luas saat menyatakan worker otomatis melakukan prewarm
image saat startup. Pada checkout yang dieksekusi,
`src/worker/sandbox.rs:683–690` hanya memulai task **reaper** saat `Shells::serve`;
build dipicu oleh jalur permintaan shell/prewarm (`start_build`, pemanggilan
pada sekitar baris 409 dan 501), bukan unconditional build dalam serve.
Pembersihan tag `rast-shell` lama tetap mengikuti build yang berhasil
(`120–145`), sedangkan reaper 60 detik memakai tracking idle sebelum remove
(`629–649`). Tidak ada permintaan shell/prewarm yang dikirim pada percobaan ini,
dan inventaris image terbukti tidak berubah.

Pembatasan direktori/default prefix Compose tetap **bukan bukti ownership
mutasi secara menyeluruh**: project override dimungkinkan dan jalur Docker
generik tetap administratif pada shared daemon. Guardrail operator tidak
menggantikan enforcement worker. Proteksi registration-only adopsi tidak
melindungi container CasaOS dari seluruh endpoint Docker generik.

## Perbaikan resolusi AppID di repo (5 Desember 2026)

**Resolusi `$AppID` diperbaiki secara terbatas; target meluluskan Compose asli
`alist` dan `big-bear-dockhand` belum terpenuhi karena mount terlarang yang
independen dari interpolasi.** Ini perubahan kode repo, bukan deployment.
Penolakan mount sistem/socket tetap dipertahankan, termasuk ketika admin
menyetujui override. Hasil H5 live sebelumnya tetap berlaku untuk biner live;
perubahan ini belum diuji lewat API host.

### Diagnosis dan batas desain

Replay offline mengikuti metode investigasi `0beed8f`: baca Compose native
asli dan `.env` bila ada ke memori, jalankan parser/`prepare_adoption`, lalu
bandingkan dengan klasifikasi fitur pada salinan memori yang token AppID-nya
sudah diganti. Tidak ada YAML mentah, nilai environment, atau hasil render
disimpan ke repo. Probe mengonfirmasi dua lapis penolakan:

- `alist`: setelah AppID diganti, bind source `/` dengan target `/host`
  diklasifikasikan sebagai restricted system directory.
- `big-bear-dockhand`: setelah AppID diganti, bind Docker socket
  `/var/run/docker.sock` tetap ditolak.
- `anaconda3`: tidak ada fitur Unsupported setelah AppID diganti; kasus ini
  berbeda dari dua app di atas.

Melonggarkan hanya gate `CompatibilityStatus::Unsupported` tidak cukup atau
aman. `prepare_adoption` juga membentuk policy yang harus lolos
`compose::validate_policy` dan memanggil `compose::check_compose_text`.
Jalur penyimpanan Store selanjutnya memakai `stage_and_validate_casa_app`,
yang memvalidasi lewat worker. Root bind tidak boleh menjadi allowed bind
root; socket juga ditolak oleh pemeriksaan Compose. Tidak ada perubahan pada
lapisan tersebut. Mendukung pencatatan app dengan mount terlarang tanpa
memberikan policy deployment memerlukan desain registration-only tersendiri,
bukan pengecualian diam-diam pada renderer saat ini.

### Implementasi terbatas

`src/casaos_store/template.rs` menambahkan `resolve_adoption_bind_source`:

1. Hanya source volume bertipe bind yang boleh memakai token persis `$AppID`
   atau `${AppID}`. ID berasal dari basename direktori app asli, divalidasi
   dengan validator nama CasaOS, tanpa lowercasing, truncation, atau pembacaan
   environment host. Project name Compose tetap literal dan tidak diubah.
2. Scanner menghormati batas token: `$AppID_SUFFIX`, `${AppID:-fallback}`,
   `$$AppID`, `$APP_ID`, serta variabel lain tetap gagal. Tidak memakai
   substitusi install-time yang juga mempunyai default TZ/PUID/PGID/DATA.
3. Cek traversal dijalankan pada source hasil substitusi. Bind relatif tetap
   di-rebase ke direktori sumber asli; mount flags dan opsi long syntax
   dipertahankan. Resolver tidak melakukan canonicalization, membuat path,
   atau mengikuti symlink; reader no-follow dan validasi worker tidak diubah.
4. Setelah resolusi, cek `$` pada struktur tetap dijalankan. Environment,
   target mount, image, port, command, project, dan named volume tidak mendapat
   pengecualian AppID. Gate Unsupported, persetujuan override, serta policy
   mount/socket tetap berlaku.

Empat unit test baru mencakup resolusi bind absolut/relatif pada short/long
syntax, preservasi mount flags/opsi, penolakan token ambigu/traversal, penolakan
mount terlarang yang juga mengandung AppID, serta preservasi ID direktori
panjang/mixed-case yang berbeda dari project name. Regresi positif telah
dijalankan sebelum fix dan gagal dengan pesan literal-path semula; delapan
test terfilter `adoption_` lolos pada putaran awal setelah fix. Review kode
terpisah tidak menemukan regresi keamanan baru; dua gap cakupan yang ditemukan
ditutup dengan kasus bind relatif dan restricted source terinterpolasi.

### Replay offline sumber native asli

Probe `/tmp/rast-appid-replay.rs` ditautkan ulang dengan library debug repo
hasil `cargo test`, bukan library cached sebelum fix. Sumber native tetap
dibaca ke memori saja. Probe menjalankan `prepare_adoption`, reader asli
`casaos_source::read`, lalu body mapping native (renderer, parse hasil, dan
`casaos::map_compose`); tidak menghubungi helper, worker, Docker, atau API live.
Mode `--check-after` meng-assert hasil renderer, reader, dan mapping untuk
kesembilan app, bukan hanya mencetak status.

| App | Renderer sebelum fix | Renderer setelah fix | Reader / mapping native setelah fix |
|---|---|---|---|
| `alist` | Gagal literal-path (`$AppID`) | Gagal Unsupported: bind `/` ke `/host` | Reader lolos; mapping tetap ditolak |
| `big-bear-dockhand` | Gagal literal-path (`$AppID`) | Gagal Unsupported: bind Docker socket | Reader lolos; mapping tetap ditolak |
| `anaconda3` | Gagal literal-path (`$AppID`) | **LOLOS** | **LOLOS**, 1 service |
| `prowlarr` | LOLOS | **LOLOS** | **LOLOS**, 1 service |
| `gopeed` | LOLOS | **LOLOS** | **LOLOS**, 1 service; shared-bind override tetap diperlukan |
| `multica` | LOLOS | **LOLOS** | **LOLOS**, 3 service |
| `blinko` | Gagal environment interpolation | Tetap gagal environment interpolation (`$TZ`) | Reader lolos; mapping tetap ditolak |
| `obsidian` | Gagal environment interpolation | Tetap gagal environment interpolation (`$TZ`) | Reader lolos; mapping tetap ditolak |
| `9router-go` | Renderer lolos; reader gagal | Renderer tetap lolos | Reader tetap gagal; dir/file UID 1000, file `0664`; mapping tidak dijalankan |

Perubahan perilaku positif tambahan adalah `anaconda3`: sumber bind AppID-nya
kini literal dan tidak ada restricted bind atau fitur Unsupported lain.
Environment app ini literal, berbeda dari `$TZ` pada `blinko`/`obsidian`.
Resolusi berlaku untuk app lain yang memakai pola bind AppID persis dan lolos
seluruh gate yang sama, bukan allowlist nama app. Tidak ada default variabel
lain yang ditambahkan. Replay ini mencakup 9 app native; 11 app lain pada scan
20 app sebelumnya tidak mempunyai sumber native dan tidak memperoleh klaim
kelulusan baru.

### Verifikasi repo dan batas hasil

- `cargo test -j 1`: **820 passed, 5 ignored**, 9 suite, exit 0, durasi test
  `532.36s`. Lima test ignored tidak dijalankan; hasil ini bukan klaim semua
  uji privileged/live sudah dilakukan. Putaran ini mendahului penambahan kasus
  bind relatif dan restricted source terinterpolasi pada dua test yang sama.
- Verifikasi final setelah penambahan kasus: `cargo fmt --all -- --check`
  lolos; `cargo test -j 1 --lib adoption_` **8 passed, 726 filtered out**;
  `cargo clippy -j 1 --all-targets -- -D warnings` lolos tanpa temuan. Seluruh
  perintah exit 0, dijalankan serial dengan satu build job dan tanpa VM aktif.
- SHA-256 sembilan file Compose native dibandingkan dengan snapshot sebelum
  replay: **9/9 identik**. Probe tidak mencetak atau menyimpan nilai environment
  maupun YAML mentah. Tidak ada perubahan pada input untuk mendapatkan hasil.
- Target meluluskan Compose asli `alist` dan `big-bear-dockhand` **belum
  tercapai**. Interpolasinya sudah ter-resolve, tetapi kedua konfigurasi itu
  tetap tidak memenuhi policy renderer saat ini. Tidak ada bypass Unsupported,
  pengecualian root/socket, atau perubahan Compose asli untuk memaksakan PASS.
- Tidak ada deploy, instalasi helper, penggantian biner `/usr/local/bin/rast`,
  restart layanan, login/GET/POST live, perintah Docker, handover lifecycle,
  perubahan Samba/CasaOS/data, atau Phase 6/7. Uji H5 live memerlukan persetujuan
  owner terpisah setelah review; hasil offline ini bukan bukti H5 live.

## Desain registration-only disederhanakan menjadi shortcut WebUI (5 Desember 2026)

**Klarifikasi owner:** `alist` dan `big-bear-dockhand` sengaja memerlukan bind
`/` dan Docker socket. Di CasaOS, kartu cukup membuka WebUI app pada portnya
sendiri di tab baru; RAST harus mempunyai perilaku shortcut yang sama.
Ini **bukan mini-adopsi** dan bukan cara meluluskan mount terlarang melalui
renderer. Status di bagian ini adalah implementasi repo/offline, bukan deploy
atau registrasi kedua app pada layanan host aktif.

### Kontrak minimal dan pemisahan alur

- Tabel baru `app_shortcuts` hanya berisi ID, nama, ikon opsional, URL WebUI
  (termasuk port/path), referensi container opsional untuk status, dan waktu
  pembuatan. Tidak ada project Compose, YAML, environment, daftar volume,
  appdata path, ownership mount, atau foreign key ke `apps`/`casa_app_instances`.
- Endpoint terpisah, admin-only dan mengikuti autentikasi/CSRF existing:
  `GET/POST /api/admin/app-shortcuts` serta
  `DELETE /api/admin/app-shortcuts/{id}`. POST bukan endpoint `adopt`.
  Field impor Compose/mount yang tidak dikenal ditolak, bukan diabaikan.
- Registrasi **tidak membaca Compose**, memanggil storage helper, mengakses
  worker Docker, mencocokkan label identitas container, atau menguji apakah URL
  dapat dijangkau. Referensi container boleh kosong atau belum ada. Docker
  mati/unavailable tidak boleh menggagalkan registrasi maupun membuka link.
- URL harus HTTP(S) absolut tanpa userinfo/kredensial; validasi hanya sintaks,
  bukan live-container verification. LAN/localhost diperbolehkan karena URL
  dibuka browser, bukan di-fetch/proxy oleh server. Ikon URL juga dibatasi
  HTTP(S); browser mengunduhnya sebagai gambar. URL/token query tidak dimasukkan
  ke audit. Audit mencatat actor/IP, aksi register/remove, dan ID shortcut.
- Tidak ada compose up/down/restart, job deployment, `managed_mounts`, import
  metadata CasaOS, atau lifecycle handover. Start/stop/logs tetap milik integrasi
  Docker existing dan **tidak ditambahkan sebagai prasyarat maupun aksi baru**
  pada shortcut. Tidak ada endpoint lifecycle khusus shortcut.
- Aturan adopsi penuh tidak berubah: `/`, `/etc`, `/proc`, dan
  `/var/run/docker.sock` tetap ditolak oleh renderer; tambahan resolver AppID
  sebelumnya bukan izin mengadopsi app dengan bind tersebut.

### Kartu dashboard dan penggunaan

1. Buka **App Shortcuts → Add shortcut**, isi nama dan URL WebUI dengan port
   yang diketahui owner. Ikon dan nama/full ID container bersifat opsional.
   Tombol **Add shortcut** di daftar app CasaOS hanya membawa nama awal ke
   formulir ini; tidak mengambil metadata dari Compose atau melakukan adopsi.
2. Shortcut muncul sebagai kartu di App Shortcuts dan app eksternal pada
   registry desktop/Applications; mekanisme drag-to-desktop/pin existing tetap
   dapat dipakai. Kartu desktop mengikuti layout appearance akun existing.
3. Klik kartu membuka URL di tab baru dengan `noopener,noreferrer`, bukan
   iframe atau jendela RAST. Ikon fallback tersedia bila ikon tidak diisi.
   Kartu tetap dapat diklik saat container tidak ditemukan atau Docker off.
4. Status pada daftar kartu hanyalah hint dari pembacaan inventaris Docker
   existing (`GET /api/docker/containers`), dicocokkan persis dengan nama/full
   ID yang disimpan; bukan pembuktian kepemilikan/label/project. Hasil bisa
   `unknown` atau `not found`. Pembacaan status tidak mengubah DB dan tidak
   menghambat link.
5. **Remove shortcut** hanya menghapus bookmark dan merekam audit. Tidak ada
   proses detach adopsi, penghapusan container, data, atau Compose asli.

### Batas pengujian

Seluruh pengujian fitur ini memakai database/direktori sementara dan build
repo. Tidak ada deployment biner, migrasi database host aktif, pembuatan
shortcut live, restart layanan, perubahan Samba/CasaOS/AppData, atau Phase 6/7.
Uji adopsi `prowlarr` yang berhenti HTTP 409 tetap merupakan hasil terpisah dan
tidak dianggap lulus lewat penambahan shortcut.

## Uji adopsi aman prowlarr (metadata-only) — berhenti terkontrol pada Step 2 (5 Desember 2026, 21:59 WIB)

**5 Desember 2026, 21:59 WIB.** Owner menyetujui uji adopsi aman metadata-only
untuk `prowlarr` mengikuti alur `Adopt into RAST Store` pada
`RAST-CASAOS-REPLACEMENT-PLAN.md` (`GET /api/admin/casa-store/adopt/prowlarr/plan`
→ `POST /api/admin/casa-store/adopt/prowlarr` tanpa lifecycle handover →
`POST /api/admin/casa-store/instances/{id}/detach`). Sesuai aturan stop bila
gate preview gagal, **eksekusi berhenti terkontrol pada Step 2 (`HTTP 409 Conflict`)**
sebelum melakukan mutasi apa pun. Tidak ada `POST` adopt, `POST` detach,
handover lifecycle, `compose up/down/restart`, modifikasi `/DATA/AppData/prowlarr`,
modifikasi `/var/lib/casaos/apps/prowlarr/docker-compose.yml`, atau perubahan
Samba/CasaOS/layanan.

### Step 1 — Baseline fresh, inventaris host, dan backup sebelum aksi (PASS)

- **Quiescence & DB awal (`21:59:19 WIB`):** `0` koneksi established ke
  `:8720`; `/var/lib/rast/rast.db` tetap kosong untuk tabel koeksistensi
  (`apps=0`, `casa_app_instances=0`, `casaos_app_imports=0`,
  `app_deployments=0`, `storage_operations=0`, `managed_mounts=0`).
- **Layanan host:** `rast.service` PID **1373** (`NRestarts=0`, `enabled`),
  `rast-worker.service` PID **8206** (`NRestarts=0`, `disabled`),
  `rast-storage-helper.service` PID **32723** (`NRestarts=0`, `enabled`),
  `casaos.service` PID **1331** (`NRestarts=0`, `enabled`).
- **Inventaris container & Compose (10 total / 7 running):** `earnapp`
  (running, tanpa label Compose), `earnapp1` (exited, tanpa label Compose),
  `omniroute_old-omniroute_old-1` (exited, project `omniroute_old`), `alist`
  (running, project `alist`, workdir `/var/lib/casaos/apps/alist`), `webdav`
  (running, project `webdav`, workdir `/var/lib/casaos/apps/webdav`),
  `cloudflared` (running, project `cloudflared`), `hgi-manager` (exited,
  project `hgi-manager`), `honeygain-pot` & `honeygain-1` (running, project
  `honeygain`), dan `dockhand` (running, project `big-bear-dockhand`, workdir
  `/var/lib/casaos/apps/big-bear-dockhand`). **Tidak ada container Docker untuk
  `prowlarr`** (maupun `gopeed` atau `multica`).
- **Inventaris mount & SMB:** mountinfo namespace web `rast.service` **74 entri**
  (SHA-256 `7d99c0c935853cf37f39d75f1b881f0ab837d37309e9055378622a58635a741a`);
  preview SMB read-only (`GET /api/admin/storage/casaos/smb-preview`, **HTTP 200**)
  mencatat **6 share** (`hdd2_HDD`, `mnt`,
  `latifangren_google_drive_1784483483`, `hdd2_HDD-1`, `magpie`, `ubuntu`),
  `writesConfig=false`.
- **Backup sebelum aksi (root-only `0700`/`0600` di `/var/backups/rast-adopt-prowlarr-oi1u2i6u/`):**
  - `backup-appdata-prowlarr.tar.gz` (**7.204.363 byte**, SHA-256
    `23b422d394dbbc330c34b87a10afc1c993ce6a47ce6b823cc2ee475205b2ce99`), mencakup
    **630 file** `/DATA/AppData/prowlarr` (`manifest_sha256`
    `adf22978528b443439712e1e7657674c1d8e4954401cb905a0ababc54b9af078`).
  - `backup-native-prowlarr.tar.gz` (**6.896 byte**, SHA-256
    `eea7860af32765ac04e6f077991162ec3a2736c108eb021cb6f740183d529ad8`), mencakup
    `/var/lib/casaos/apps/prowlarr/docker-compose.yml` (SHA-256
    `dbd998f792d0b1342be1b12ab9961c487ff126adde37504c541b39fc152a8b9b`) dan
    `docker-compose.yml.bak`.

### Step 2 — Preview rencana adopsi & alasan penghentian (`HTTP 409 Conflict`)

- Login fresh khusus uji (hanya di memori, tanpa menyimpan credential/cookie)
  berhasil **HTTP 200** pada **21:59:20 WIB**.
- `GET /api/admin/casa-store/adopt/prowlarr/plan` pada
  **2026-12-05T21:59:21.018335+07:00** mengembalikan **HTTP 409 Conflict**:
  - `error.code`: `"conflict"`
  - `error.message`: `"Docker has no matching non-one-off container for every Compose service"`
- **Akar masalah dan keputusan:**
  1. `prepare_adoption` (`src/api/casaos_store/adoption.rs`) berhasil membaca dan
     memetakan `/var/lib/casaos/apps/prowlarr/docker-compose.yml`, tetapi
     `verify_adoption_identity` mensyaratkan adanya minimal satu container Docker
     non-one-off (running atau exited) yang label `com.docker.compose.*`-nya
     cocok untuk setiap service Compose. Karena `prowlarr` tidak memiliki
     container di daemon Docker host, endpoint menolak preview dengan `409 Conflict`.
  2. Sesuai aturan stop pada Step 2 (`"Bila gate mana pun gagal atau preview
     mencurigakan: hentikan, kembalikan ke state asal (detach bila sudah adopt),
     laporkan"`), alur dihentikan tanpa memanggil
     `POST /api/admin/casa-store/adopt/prowlarr`.
  3. Endpoint fallback `POST /api/admin/storage/casaos/apps/prowlarr/adopt`
     **tidak digunakan** karena jalur `casa-store` tersedia dan merespons normal
     dengan penolakan identitas container yang memang diharapkan oleh desain
     guardrail (`RAST-CASAOS-REPLACEMENT-PLAN.md`).
  4. Keterbatasan host saat ini: belum ada app di antara 20 direktori
     `/DATA/AppData` yang memenuhi kedua syarat alur `casa-store` secara
     bersamaan — tiga app yang lolos `prepare_adoption` (`prowlarr`, `gopeed`,
     `multica`) tidak punya container pada host, sedangkan dua app yang memiliki
     pasangan AppData + Compose native + container (`alist` dan
     `big-bear-dockhand`/`dockhand`) masih ditolak `prepare_adoption` (`HTTP 400`
     `$AppID` literal-path).

### Verifikasi preservasi host & panduan rollback per langkah

- **Verifikasi pasca-stop (`21:59:21 WIB`):** seluruh layanan unchanged
  (`rast.service` PID **1373**, `rast-worker.service` PID **8206**,
  `rast-storage-helper.service` PID **32723**, `casaos.service` PID **1331**,
  seluruhnya `NRestarts=0`), `0` crash/restart CasaOS baru pada journal jendela
  uji, seluruh 10 container/7 running identik dengan baseline, mountinfo host &
  web (`74` entri) identik, seluruh hash config/binary/Samba/Compose identik,
  dan tabel DB tetap kosong (`apps=0`, `casa_app_instances=0`,
  `casaos_app_imports=0`, `app_deployments=0`, `storage_operations=0`,
  `managed_mounts=0`).
- **Undo / rollback per langkah:**
  - **Step 1 (backup & snapshot):** baca-saja terhadap host; jika direktori
    bukti/backup tidak lagi diperlukan, hapus manual
    `sudo rm -rf /var/backups/rast-adopt-prowlarr-oi1u2i6u`. (Bila pemulihan
    `/DATA/AppData/prowlarr` atau `/var/lib/casaos/apps/prowlarr` pernah
    diperlukan di uji mendatang, ekstrak dari dua arsip `.tar.gz` di direktori
    tersebut.)
  - **Step 2 (GET plan preview):** murni read-only (`0` perubahan DB/disk/Docker);
    tidak ada state yang perlu di-detach.
  - **Step 3–5 (POST adopt / verifikasi / detach):** tidak dieksekusi karena
    berhenti pada Step 2.
- **Artefak bukti root-only:** `/var/backups/rast-adopt-prowlarr-oi1u2i6u/`
  (`0700`, file `0600`): `baseline.json`, `prowlarr-appdata-manifest.json`,
  `backup-appdata-prowlarr.tar.gz`, `backup-native-prowlarr.tar.gz`,
  `step2-login.json`, `step2-smb-preview.json`,
  `step2-adopt-plan-prowlarr.json`, dan `post-step2-check.json`.

## Retry helper 7: H1-H6 PASS dengan gate H5 prowlarr (5 Desember 2026, 21:38-21:40 WIB)

**5 Desember 2026, 21:38-21:40 WIB.** Owner mengotorisasi retry #7
(`H1-H6`) dengan baseline fresh pascareboot (`~21:09 WIB`), verifikasi handshake
Docker worker yang sudah berjalan manual (`21:14 WIB`), dan target app H5
utama `prowlarr` hasil rekomendasi scan `95c47cc`. Tidak ada restart
`rast.service`, `casaos.service`, atau `rast-worker.service`; tidak ada
perubahan `/etc/rast/rast.toml`, `/etc/casaos/casaos.conf`, `/DATA`, container
Docker, atau biner CasaOS; tidak ada `POST` adopt/import/install/handover/lifecycle;
dan tidak ada prune. **Hasil keseluruhan: H1-H6 PASS; tidak diperlukan rollback.**

### Hasil per gate

| Gate | Hasil dan bukti |
|---|---|
| **H1** | Baseline fresh **21:38:49 WIB**: **0 koneksi established** ke `:8720`; `storage_operations=0`, `managed_mounts=0`; 10 container/7 running (`earnapp`, `alist`, `webdav`, `cloudflared`, `honeygain-pot`, `honeygain-1`, `dockhand`, seluruhnya up sejak boot). `casaos.service` PID **1331**, `NRestarts=0`, start **21:08:51 WIB**; `rast.service` PID **1373**, `NRestarts=0`, start **21:08:51 WIB**; `rast-worker.service` PID **8206**, `NRestarts=0`, start **21:14:11 WIB**, `UnitFileState=disabled`. Handshake soket `/run/rast/worker.sock` (`op=version` sebagai `rast`) mengembalikan `ok=true`. `rast-storage-helper.service` awal **not-found/inactive**, PID **0**. Mountinfo web baseline **74 entri**, SHA-256 `7d99c0c935853cf37f39d75f1b881f0ab837d37309e9055378622a58635a741a`. Hash native `prowlarr`: `dbd998f792d0b1342be1b12ab9961c487ff126adde37504c541b39fc152a8b9b`. |
| **H2** | Prasyarat direktori/identitas lolos tanpa perubahan membership atau permission: web `rast` UID **996**, `rast-worker` UID **994**, grup `rast` GID **986**; pemilik data cocok, `runuser -u rast -- test -x` seluruh path lolos, tanpa override socket/peer pada `rast.service`. |
| **H3** | `sudo /usr/local/bin/rast --config /etc/rast/rast.toml storage enable` **exit 0** pada **21:39:15 WIB**. Unit managed ditulis, `active/running`, dan `enabled` saat boot; PID **32723**, `NRestarts=0`, start **21:39:15 WIB**. Proses UID **0** (`0 0 0 0`); `/proc/32723/exe` cocok hash `/usr/local/bin/rast` (`f6564494a86f72c8db42b77bef9349a276a9e0d7a85ccb9e3c46d6db369a689d`). Env allowlist: `RAST_STORAGE_HELPER_PEER_USER=rast`, `RAST_BACKUP_DIR=/var/lib/rast/backups`, tanpa override socket. Parent `/run/rast-storage` **0750 root:rast**, socket `/run/rast-storage/helper.sock` **0660 root:rast**. `rast.service`, `casaos.service`, dan `rast-worker.service` tidak direstart. |
| **H4** | `storage status` sebagai `root` **exit 0** dan sebagai `rast` **exit 0**, keduanya `storage helper: on (rast-storage-helper.service, version 0.11.0)`. Caller `nobody` ditolak (**exit 1**). Seluruh pemeriksaan baseline pasca-H4 tetap cocok. |
| **H5** | Login fresh khusus retry #7 **HTTP 200** pada **21:39:53.448257 WIB** (cookie hanya di memori). Cek report coexistence (`GET /api/admin/storage/casaos`, **HTTP 200** pada **21:39:53.519133 WIB**) mengonfirmasi `dockerAvailable=true`, `dockerReason="docker worker is reachable"`, `detected=true`, `appdataReadable=true`, `app_count=20`, `port_conflict_count=0`, `import_count=0`, `adopted_mount_count=0`. **Gate satu app utama (`GET /api/admin/storage/casaos/apps/prowlarr`):** **HTTP 200** pada **21:39:53.545424 WIB**, tanpa Compose lokal, path native cocok (`/var/lib/casaos/apps/prowlarr/docker-compose.yml`), tanpa `mappingError`, 1 service / 1 volume / 1 port, hanya nama variabel environment (`PGID`, `PUID`, `TZ`). Ekspansi baca read-only ke **9 app native** (bukti numerik tiap app disimpan sebelum evaluasi): **3/9 HTTP 200** (`prowlarr`, `gopeed`, `multica`) dan **6/9 HTTP 400** (`9router-go`, `alist`, `anaconda3`, `big-bear-dockhand`, `blinko`, `obsidian`), cocok 100% dengan scan offline `95c47cc` maupun `has_mapping_error` pada report coexistence, tanpa error `500`/`503`/transport. |
| **H6** | Verifikasi preservasi penuh pada **21:39:55 WIB: 28/28 checks PASS**. Seluruh hash (termasuk exe CasaOS, biner RAST, config, fstab, Samba, unit), metadata container (10 total / 7 running, uptime tidak berubah), tabel storage (`storage_operations=0`, `managed_mounts=0`), `0` koneksi established ke `:8720`, mountinfo host & web (`74` entri), identitas/grup, metadata direktori, serta stabilitas helper (`MainPID=32723`, `NRestarts=0`, exe hash, `0750/0660`) tetap identik. `casaos.service` tetap PID **1331**, `NRestarts=0`, dengan **29 entri journal** dan **0 marker fatal/crash/restart baru**. |

### Ringkasan ekspansi baca 9 app native (H5)

Seluruh bukti per-app hanya menyimpan timestamp, method, URL, status HTTP
numerik, dan diagnostik tersanitasi (tanpa body mentah, Compose, `.env`,
cookie, atau token).

| App native | Status HTTP live | Hasil dan konsistensi dengan scan `95c47cc` |
|---|---|---|
| `prowlarr` (gate utama) | **200** | **PASS mapping** (1 service, 1 volume, 1 port; cocok) |
| `gopeed` | **200** | **PASS mapping** (1 service, 2 volume, 1 port; cocok) |
| `multica` | **200** | **PASS mapping** (3 service, 2 volume, 2 port; cocok) |
| `9router-go` | **400** | Penolakan source/ownership yang sudah diprediksi (UID 1000 / `0664`; bukan error helper) |
| `alist` | **400** | Penolakan `$AppID` literal-path yang sudah diprediksi (bukan error helper) |
| `anaconda3` | **400** | Penolakan `$AppID` literal-path yang sudah diprediksi (bukan error helper) |
| `big-bear-dockhand` | **400** | Penolakan `$AppID` literal-path yang sudah diprediksi (bukan error helper) |
| `blinko` | **400** | Penolakan `$AppID` environment interpolation yang sudah diprediksi (bukan error helper) |
| `obsidian` | **400** | Penolakan `$AppID` environment interpolation yang sudah diprediksi (bukan error helper) |

### Status akhir host & bukti

- **Helper tetap terpasang, aktif, dan boot-enabled:** `rast-storage-helper.service`
  `active/running` (PID **32723**, `NRestarts=0`, `UnitFileState=enabled`).
- **Layanan lain tidak direstart dan tetap utuh:** `rast.service` PID **1373**
  (`NRestarts=0`, `enabled`), `casaos.service` PID **1331** (`NRestarts=0`,
  `enabled`, 0 fatal error pada jendela), `rast-worker.service` PID **8206**
  (`NRestarts=0`, tetap `disabled` saat boot).
- **Batas yang tetap berlaku:** berfungsinya `prowlarr`/`gopeed`/`multica`
  membuktikan jalur helper-ke-API native berjalan bersih; **6 app native lain**
  tetap mengembalikan HTTP 400 pada `prepare_adoption`/reader safety sebelum
  perubahan parser/ownership terpisah, dan **0 operasi mutasi** (adopt,
  import, handover, mount, SMB) yang dieksekusi pada tahap ini.
- Bukti root-only: `/var/backups/rast-storage-retry7-g5fdkcsh/` (**0700**, seluruh
  20 file **0600**): `baseline.json`, `pre-h3-checks.json`, `h3-enable.json`,
  `h3-verification.json`, `h4-handshakes.json`, `h5-login-response.json`,
  `h5-casaos-report-response.json`, `h5-casaos-report-summary.json`,
  `h5-response-prowlarr.json`, `h5-prowlarr-gate.json`, `h5-response-*.json`
  (8 app lain), `h5-mapping-summaries.json`, dan `h6-verification.json`.

## Scan read-only 20 app CasaOS untuk kandidat gate H5

**5 Desember 2026, 18:48-19:06 WIB.** Scan offline dan read-only dilakukan
terhadap 20 app hasil `scan_appdata()` setelah diagnosis HTTP 400 `alist`
(`0beed8f`). Tidak ada helper dipasang atau dijalankan, tidak ada login/GET
HTTP live, tidak ada Cargo rebuild, Docker, mount, staging disk, restart
layanan, atau perubahan `/DATA`, Compose, maupun biner CasaOS.

### Metode dan cakupan verifikasi

- Probe offline `/tmp/rast-h5-candidate-scan.rs` ditautkan ke library RAST
  cached `target/debug/deps/librast-a6c8ed49544fce19.rlib` (revisi kode jalur
  terkait identik dengan `78bdb5b`). Probe membaca sumber native di
  `/var/lib/casaos/apps/<app>/docker-compose.yml` (dan `.env` bila ada) ke
  memori saja, memeriksa Compose lokal di `/DATA/AppData/<app>`, mendeteksi
  token `$` struktural (nama token saja, tanpa nilai), lalu memanggil
  `yaml::parse_yaml`, `template::prepare_adoption(..., true)`, dan rantai
  mapping `casaos::map_compose`.
- Untuk empat app yang lolos `prepare_adoption`, probe tambahan
  `/tmp/rast-native-mapping-verify.rs` menjalankan body persis
  `map_native_source` beserta syarat keamanan reader `casaos_source::read`
  (ancestor root-owned tanpa group/world-write `0o022`, app dir root-owned,
  file regular root-owned, `nlink=1`, tanpa `0o022`, non-symlink, <= 512 KiB).
- Isi mentah Compose, `.env`, nilai konfigurasi, kredensial, dan cookie tidak
  dicetak atau disimpan.

### Tabel hasil scan (20 app)

Seluruh 20 direktori AppData di `/DATA/AppData/<app>` **tidak memiliki Compose
lokal**. Sebelas app juga tidak memiliki `/var/lib/casaos/apps/<app>/docker-compose.yml`
sehingga belum bisa memakai jalur native ini.

| App | Compose lokal | Sumber native | `$` struktural | `prepare_adoption` | `map_native_source` & reader safety | Kompleksitas (svc/vol/port) |
|---|---|---|---|---|---|---|
| `9router-go` | Tidak | Ada | Tidak | **LOLOS** | `map_native_source` LOLOS, **reader safety GAGAL** (dir/file UID 1000, file mode `0664`) | 1 / 1 / 1 |
| `alist` | Tidak | Ada | Ya (`$AppID`) | **400 literal-path** | Tidak dijalankan | 1 / 2 / 1 |
| `anaconda3` | Tidak | Ada | Ya (`$AppID`) | **400 literal-path** | Tidak dijalankan | 1 / 1 / 1 |
| `bazarr` | Tidak | Tidak | — | Tidak ada sumber native | — | — |
| `big-bear-dockhand` | Tidak | Ada | Ya (`$AppID`) | **400 literal-path** | Tidak dijalankan | 1 / 2 / 1 |
| `big-bear-seerr` | Tidak | Tidak | — | Tidak ada sumber native | — | — |
| `blinko` | Tidak | Ada | Ya (`$AppID`) | **400 environment interpolation** (`error lain`) | Tidak dijalankan | 2 / 2 / 1 |
| `casaos-cloudflared` | Tidak | Tidak | — | Tidak ada sumber native | — | — |
| `config` | Tidak | Tidak | — | Tidak ada sumber native | — | — |
| `crawl4ai` | Tidak | Tidak | — | Tidak ada sumber native | — | — |
| `gopeed` | Tidak | Ada | Tidak | **LOLOS** | **LOLOS** (keduanya) | 1 / 2 / 1 |
| `jellyfin` | Tidak | Tidak | — | Tidak ada sumber native | — | — |
| `multica` | Tidak | Ada | Tidak | **LOLOS** | **LOLOS** (keduanya) | 3 / 2 / 2 |
| `n8n` | Tidak | Tidak | — | Tidak ada sumber native | — | — |
| `obsidian` | Tidak | Ada | Ya (`$AppID`) | **400 environment interpolation** (`error lain`) | Tidak dijalankan | 1 / 1 / 2 |
| `prowlarr` | Tidak | Ada | Tidak | **LOLOS** | **LOLOS** (keduanya) | 1 / 1 / 1 |
| `pycharm` | Tidak | Tidak | — | Tidak ada sumber native | — | — |
| `qbittorrent` | Tidak | Tidak | — | Tidak ada sumber native | — | — |
| `radarr` | Tidak | Tidak | — | Tidak ada sumber native | — | — |
| `sonarr` | Tidak | Tidak | — | Tidak ada sumber native | — | — |

Ringkasan kategori:
- **3 app lolos penuh** (`prowlarr`, `gopeed`, `multica`): tanpa Compose lokal,
  tanpa `$` struktural, lolos `prepare_adoption`, lolos `map_native_source`, dan
  lolos pemeriksaan keamanan file reader.
- **1 app lolos renderer tetapi tertolak reader safety** (`9router-go`): file
  native dimiliki UID 1000 (bukan root) dengan mode `0664` (group-writable),
  sehingga bila diuji live melalui helper akan ditolak oleh `casaos_source::read`
  (`unsafe_casaos_source` → HTTP 400).
- **5 app ditolak `prepare_adoption` dengan HTTP 400**: `alist`, `anaconda3`,
  `big-bear-dockhand` (`400 literal-path` karena `$AppID` di struktur), serta
  `blinko` dan `obsidian` (`400 environment interpolation` karena referensi
  `$AppID` pada blok environment).
- **11 app tidak memiliki sumber native** di `/var/lib/casaos/apps/<app>/docker-compose.yml`.

### Rekomendasi kandidat H5 (belum dieksekusi)

1. **Kandidat utama: `prowlarr`**
   - Tanpa Compose lokal di `/DATA/AppData/prowlarr`; sumber native
     `/var/lib/casaos/apps/prowlarr/docker-compose.yml` (`15444` byte, SHA-256
     `dbd998f792d0b1342be1b12ab9961c487ff126adde37504c541b39fc152a8b9b`, tanpa
     `.env`).
   - Tidak mengandung `$` struktural; lolos syarat keamanan reader (`uid=0`,
     file `0600`, `nlink=1`, non-symlink, dir `0777` diizinkan kode), lolos
     `prepare_adoption`, dan lolos `map_native_source`.
   - Paling sederhana di antara semua kandidat yang lolos penuh: **1 service,
     1 volume, 1 port**.
2. **Kandidat cadangan: `gopeed`**
   - Tanpa Compose lokal di `/DATA/AppData/gopeed`; sumber native
     `/var/lib/casaos/apps/gopeed/docker-compose.yml` (`38272` byte, SHA-256
     `f17a930868438d911682eb9046e834a837d666fd8619b38b113d2abc36c05dc6`, tanpa
     `.env`).
   - Tidak mengandung `$` struktural; lolos syarat keamanan reader (`uid=0`,
     file `0600`, `nlink=1`, non-symlink), `prepare_adoption`, dan
     `map_native_source`.
   - Lebih sederhana dari `multica` (**1 service, 2 volume, 1 port** vs
     `multica` dengan **3 service, 2 volume, 2 port**). `9router-go` tidak
     dipilih karena gagal syarat kepemilikan/permission reader.

### Batas dan kondisi host

Scan ini hanya rekomendasi offline; **retry helper tidak dijalankan dan tetap
memerlukan persetujuan terpisah dari owner**. Seluruh layanan host tetap tidak
berubah saat scan berakhir: `rast.service` PID **2420891** (`NRestarts=0`),
`casaos.service` PID **2951606** (`NRestarts=0`), `rast-worker.service` PID
**2420789** (`NRestarts=0`), dan `rast-storage-helper.service` tetap
**not-found/inactive** (`MainPID=0`).

## Investigasi read-only HTTP 400 alist setelah retry helper 6

**5 Desember 2026, 18:11-18:23 WIB.** Otorisasi hanya investigasi dan
pencatatan; tidak ada perbaikan implementasi, retry/enable helper, restart
layanan, atau perubahan sumber native/AppData. Tidak mengakses direktori build
CasaOS atau loop observasi terpisah. Kredensial tidak dipakai karena reproduksi
HTTP tambahan tidak diperlukan untuk temuan ini.

### Kesimpulan dan batas kepastian

**Penyebab paling mungkin HTTP 400 retry #6 adalah penolakan interpolasi
struktural pada bind source native `alist` yang masih mengandung `$AppID`.**
Variabel yang disebut di sini adalah **nama token**, bukan nilai konfigurasi.
Endpoint preview memakai renderer **safe adoption**, bukan sekadar parser YAML;
renderer menuntut project name literal dan path/struktur yang sudah resolved.
Ia tidak menyubstitusi variabel CasaOS pada mount tersebut sebelum pemeriksaan
struktur. Dengan demikian helper bisa lolos handshake, tetapi preview tetap
mengembalikan HTTP 400 setelah sumber dibaca.

Temuan tersebut **direproduksi offline dengan fungsi Rust asli** terhadap
sumber native saat investigasi. Namun body error historis 17:35:13 tidak
tersimpan dan journal tidak mempunyai entri untuk request itu. Karena itu
kesamaan pesan error historis tidak dapat dibuktikan langsung; statusnya
**penyebab paling kuat didukung bukti**, bukan klaim telah membaca kembali
body error lama. Sumber memiliki mtime lama dan pemeriksaan keamanan baca saat
ini lolos, tetapi tidak ada hash/snapshot sumber pada tepat waktu request
17:35:13 untuk membuktikan byte historisnya identik.

### 1. Journal dan bukti retry

- `journalctl -u rast.service`, **17:35:10-17:35:17 WIB**: **0 entri**;
  perluasan **17:34:00-17:36:30 WIB** juga **0 entri**. Tidak ada pesan server
  yang dapat dijadikan penyebab langsung 400.
- Ini sesuai `src/error.rs:100-110`: `AppError::into_response` hanya mencatat
  `request failed` otomatis ketika status **5xx**; 400 tetap menghasilkan JSON
  `error.code`/`error.message`, tetapi tidak otomatis masuk journal tersebut.
- Bukti retry dikonfirmasi: login **HTTP 200**, GET `alist` **HTTP 400** pada
  **17:35:13.273243 WIB**; root/web handshake berhasil, nobody ditolak.
  `h5-response-alist.json` sengaja tidak menyimpan raw body. Proyeksi frasa
  allowlist tidak cukup untuk mengidentifikasi pesan generik mapping native.

### 2. Jalur kode dan seluruh cabang HTTP 400 yang relevan

| Tahap | Validasi/hasil |
|---|---|
| Nama app, `src/api/host_storage.rs:1511-1548` | Nama harus satu komponen aman, tidak hidden/traversal, panjang <=128. Invalid menghasilkan **400**; app tidak ditemukan hasilnya **404**. `alist` valid dan ditemukan. |
| Pemilihan sumber, `src/api/host_storage.rs:1549-1563` | Compose lokal bila ada memakai Docker `compose_inspect`/map dan meneruskan error client tersebut; bila **tidak ada**, masuk `native_mapping`. Jalur lokal tidak dipilih untuk `alist`. |
| Native helper, `src/host_storage/casaos_mapping.rs:18-42` | Nama native invalid atau helper error code `unsafe_casaos_source` menghasilkan **400**. Sumber tidak ada menghasilkan **404** pada caller. Helper unavailable/error lain menghasilkan **503**, bukan 400. |
| Native reader, `src/host_storage/casaos_source.rs:18-45,82-106` | Open descriptor no-follow; ancestor root-owned tanpa group/world-write, app dir root-owned; file regular root-owned, single-link, tidak group/world-write, bounded, UTF-8. Mode app dir `0777` sendiri **diizinkan secara eksplisit**; jangan menyamakannya dengan kegagalan file safety. |
| Mapping native, `src/host_storage/casaos_mapping.rs:45-66` | Memanggil `prepare_adoption(..., true)` sebelum membuat mapping. Semua error renderer dibungkus **400** dengan pesan kode: `cannot safely map native CasaOS configuration; review its Compose features and interpolation`. Parse YAML hasil renderer yang gagal juga **400**. |
| Renderer, `src/casaos_store/template.rs:910-1119` | Memvalidasi project literal, sintaks `.env`, env_file/environment, path relatif tanpa traversal, interpolasi struktural, kompatibilitas fitur dan policy/Compose. `approve_overrides=true` tidak mengizinkan konfigurasi Unsupported atau interpolasi struktural. |

Pemeriksaan penentu di `src/casaos_store/template.rs:1076-1092`: metadata
`x-casaos` root dan environment service dikeluarkan dari dokumen struktural;
jika representasi struktur tersebut **masih mengandung `$`**, renderer
mengembalikan `BadRequest`. Pada `alist`, satu-satunya lokasi nilai bertanda `$`
adalah **`services.alist.volumes[0].source`**, token **`$AppID`**. Ia tetap ada
di struktur, sehingga pemeriksaan menolak sebelum klasifikasi fitur berikutnya.

### 3. Korelasi data tanpa menampilkan sumber/rahasia

- `/DATA/AppData/alist`: direktori **0755 root:root**, hanya subdirektori `data`,
  tanpa Compose lokal atau symlink pada entry yang diperiksa.
- Native `/var/lib/casaos/apps/alist/docker-compose.yml`: regular **0600
  root:root**, single-link, **30304 byte**, bukan symlink. Mtime
  **2 November 2026 03:42:20.975472 WIB**. SHA-256
  `ce48604a8b9a7c31df445694f0b3ba583325bfa807f7ec5148ba2586efdafdb3`.
  `.env` native **tidak ada**, sehingga reader memberikan dotenv kosong.
- Ancestor `/var`, `/var/lib`, `/var/lib/casaos`, `/var/lib/casaos/apps` semuanya
  root-owned **0755**. Open descriptor no-follow dan metadata file sesuai
  syarat reader saat investigasi. App dir `alist` **0777 root:root** tidak
  melanggar syarat khusus app dir pada kode tersebut.
- YAML dapat diparse oleh parser Rust RAST asli, project name valid/literal,
  satu service, tanpa environment/env_file service. Bind source absolute,
  tanpa komponen parent, tetapi mengandung satu token `$AppID`; nilai path
  lengkap, Compose dan `.env` tidak dicetak/disimpan.

### 4. Replay offline dan uji pembeda dalam memori

Probe diagnostik `/tmp/rast-http400-diagnose.rs` ditautkan ke library RAST
cached `target/debug/deps/librast-a6c8ed49544fce19.rlib`, bukan memulai web atau
helper. Ia hanya membaca source native ke memori dan memanggil parser/renderer.
Tidak ada Cargo rebuild, Docker, mount, atau staging hasil renderer ke disk.
Kode jalur terkait di HEAD identik dengan revisi biner fork terdokumentasi
`78bdb5b` (`git diff --quiet` pada tujuh file terkait, exit 0). Hash executable
web `/proc/2420891/exe` dan `/usr/local/bin/rast` tetap
`f6564494a86f72c8db42b77bef9349a276a9e0d7a85ccb9e3c46d6db369a689d`.
Replay library cached bukan capture ulang respons executable live.

Perintah replay:

```sh
sudo -n /tmp/rast-http400-diagnose /var/lib/casaos/apps/alist/docker-compose.yml
```

Output aman, direproduksi beberapa kali:

```text
actual_yaml_parser=PASS
bind_source_contains_AppID_variable=true
in_memory_AppID_literal_probe=FAIL http_status=400 unsupported_features=true literal_identity_paths_error=false
actual_prepare_adoption=FAIL http_status=400 literal_identity_paths_error=true
```

- Input **asli**: parser lolos, `prepare_adoption` menghasilkan **400**, dan
  pesan persis cocok dengan literal kode di `template.rs:917`:
  `adoption requires a literal Compose project name and fully resolved paths; review the original configuration first`.
- Probe pembeda mengganti `$AppID` dengan literal `alist` **di salinan string
  memori saja**: penolakan literal/path hilang; pemeriksaan berlanjut lalu
  menghasilkan **400 Unsupported features** (`template.rs:1095-1098`). Ini
  membuktikan interpolasi merupakan blocker awal pada input sekarang, tetapi
  **tidak membuktikan substitusi satu token akan meluluskan mapping/adopsi**.
  Penolakan fitur lanjutan belum dirinci dan bukan akar pertama yang diamati.
- Tidak ada HTTP repro/login baru: helper sekarang tidak terpasang. GET dalam
  keadaan tersebut berpotensi berhenti pada **503 sebelum renderer**, jadi
  bukan reproduksi setara request retry #6. Tidak menyalakan helper untuk
  menutup keterbatasan bukti historis.

### 5. Hipotesis terurut dan bukti penolak

| Hipotesis | Bukti pendukung | Bukti penolak/batas |
|---|---|---|
| **Interpolasi bind source ditolak renderer — paling kuat** | Token struktural ditemukan; parser asli lolos; renderer asli menghasilkan 400 yang cocok literal/path guard; substitusi RAM menghilangkan penolakan awal. | Body historis tidak tersedia; hasil berlaku pasti untuk sumber saat investigasi, inferensi kuat untuk 17:35:13. |
| **Native source unsafe — alternatif lebih lemah** | Kode juga dapat memetakan `unsafe_casaos_source` ke 400. | Semua syarat descriptor/owner/mode/link/size saat investigasi lolos. Mode app dir 0777 diizinkan kode; handshake root/web lolos. Metadata saat persis request historis tidak direkam lengkap. |
| **Fitur Compose Unsupported** | Probe sesudah substitusi RAM menghasilkan kategori ini. | Pada input asli penolakan interpolasi terjadi lebih dulu; bukan penjelasan pertama replay asli. Jangan menyimpulkan mapping akan lolos hanya dengan substitusi. |
| **Nama/app hilang, YAML rusak, atau auth/helper unavailable** | Dapat menggagalkan endpoint secara umum. | Nama/project valid, app/file ada, parser asli lolos; app hilang biasanya 404, auth 401/403, unavailable 503. Bukti handshake dan login lolos serta status 400 tidak mendukung ini sebagai penyebab utama. |

### Hasil akhir dan bukti

Tidak ada fix/retry helper. Web tetap PID **2420891**/`NRestarts=0`, CasaOS
**2951606**/`0`, worker **2420789**/`0`; helper **not-found/inactive, PID 0**
pada pemeriksaan akhir. Tidak ada POST adopt/import/lifecycle, restart,
perubahan konfigurasi, file data, container, biner atau prune.

Bukti tambahan tersanitasi:
`/var/backups/rast-storage-retry6-swm0652z/http400-investigation/findings.json`
(parent **0700**, file **0600**), beserta `offline-probe.rs` (**0600**) agar
probe dapat diperiksa/dibangun ulang. JSON berisi hash/metadata sumber, output
replay aman, hash probe, dan batas bukti; tidak berisi Compose/source native,
body mentah, kredensial, cookie atau token. **Menunggu keputusan owner; tidak
ada perbaikan otomatis.**

## Retry helper 6: harness diperbaiki, H5 HTTP 400 dan rollback

**5 Desember 2026, 17:30-17:36 WIB.** Pengguna mengotorisasi dua bagian
berurutan: perbaikan harness beserta commit/push, kemudian retry H1-H6 dengan
baseline fresh setelah deployment patch CasaOS yang dilaporkan pengguna.
Tidak ada perubahan biner/konfigurasi CasaOS, direktori build CasaOS, loop
observasi terpisah, web RAST, data `/DATA`, atau lifecycle container.

### Bagian 1: bukti HTTP sebelum gate

Harness sebelumnya hanya ada di `/tmp/rast-storage-retry5-h5.py`, bukan file
tracked. Versi diperbaiki kini tracked sebagai `scripts/storage-helper-h5.py`,
dengan tes offline `scripts/test-storage-helper-h5.py`. Commit **`1a86c53`**
(`fix(phase5): persist safe H5 HTTP evidence before gates`) sudah dipush sebelum
retry live. **8 tes offline PASS**, tanpa jaringan atau pemasangan helper:
login/mapping gagal, urutan penyimpanan sebelum rollback, respons sukses,
error nested/non-JSON, kegagalan transport, serta status numerik yang sudah
tersedia ketika pembacaan body terputus.

Sebelum gate HTTP, harness menyimpan **status numerik, URL, method, timestamp**,
dan ringkasan error dari proyeksi frasa allowlist. Body mentah/header tidak
persist; kredensial/cookie/token hanya di memori. Teks error yang tidak dikenali
sengaja dihilangkan, bukan disalin sebagai potongan bebas yang berisiko rahasia.
Karena itu bukti status HTTP lebih baik dari retry #5, tetapi diagnosis tetap
terbatas bila error tidak mengandung frasa allowlist.

### Bagian 2: retry live

| Gate | Hasil |
|---|---|
| **H1** | Baseline fresh **17:33:59 WIB**: 0 established ke `:8720`, `storage_operations=0`, `managed_mounts=0`; 10 container/7 running. CasaOS PID **2951606**, `NRestarts=0`, start **17:18:57 WIB** diverifikasi live, bukan disalin dari laporan pengguna. Hash executable CasaOS yang sedang berjalan ditambahkan ke baseline tanpa membaca direktori build atau mengubah biner. |
| **H2** | Prasyarat direktori, pemilik data, akun/grup dan ketiadaan override peer/socket lolos. Web tetap UID **996**, grup **986**. Baseline dicek ulang sebelum enable. |
| **H3** | `storage enable` sukses, helper root PID **2965475**, active/running dan enabled saat boot, `NRestarts=0`. Executable cocok hash biner RAST baseline; environment allowlist peer `rast`/backup `/var/lib/rast/backups` sesuai; parent/socket **0750/0660 root:rast**. Web tidak direstart. |
| **H4** | Root dan akun web `rast` sama-sama **exit 0**, status helper versi **0.11.0**; `nobody` ditolak (**exit 1**). Baseline pasca-H4 tetap cocok. |
| **H5** | Login fresh **HTTP 200** pada **17:35:13.227901 WIB**. `alist` diverifikasi tidak memiliki Compose lokal, memiliki sumber native. GET `/api/admin/storage/casaos/apps/alist` **HTTP 400** pada **17:35:13.273243 WIB**. Bukti disimpan sebelum gate gagal; berhenti pada app pertama, tidak memperluas ke sembilan app. |
| **H6** | Tidak dicapai sebagai gate sukses setup. Sebagai gantinya dilakukan pemeriksaan preservasi pascarollback. |

Bukti kegagalan yang aman:

```json
{
  "timestamp": "2026-12-05T17:35:13.273243+07:00",
  "method": "GET",
  "url": "http://192.168.100.40:8720/api/admin/storage/casaos/apps/alist",
  "http_status": 400,
  "body_omitted": true,
  "error_summary": {
    "format": "json",
    "diagnostics": [],
    "detail": "no recognized safe diagnostic; free text omitted"
  }
}
```

**Error gate persis:** `GET /api/admin/storage/casaos/apps/alist: HTTP 400; see h5-response-alist.json`.
Respons error berbentuk JSON, tetapi tidak menghasilkan frasa diagnostik aman
yang dikenali harness. **Penyebab belum ditetapkan**; HTTP 400 bukan bukti
spesifik kegagalan socket, peer, sumber native, atau patch CasaOS. Tidak ada
pengulangan login/GET, investigasi lanjutan, atau perbaikan host improvisasi
setelah gate gagal.

### Rollback dan kondisi akhir

Pemeriksaan quiescence sebelum rollback lolos (0 established, operasi storage
kosong). `storage disable` **exit 0**, selesai **17:35:14 WIB**. Helper kembali
**not-found/inactive/dead, MainPID=0**; enable-at-boot/unit/socket runtime hilang.
Tidak ada unmount atau penghapusan trees/database, perubahan fstab/SMB,
POST import/adopt/install/handover/lifecycle, maupun prune.

Verifikasi **17:36:12 WIB: 22/22 PASS**. Hash biner/config/fstab/Samba/unit serta
executable CasaOS, metadata direktori, identitas/grup, mountinfo host/web,
container ID/status/StartedAt/RestartCount/image, dan tabel storage tetap cocok
baseline. Web tetap PID **2420891**/`NRestarts=0`, worker **2420789**/`0` dan
masih disabled saat boot. Mountinfo web baseline baru **73 entri**, SHA-256
`0354ecfa9f4de9c954a4b562a107c239041074dd3da0d9e10fdac78ca7b4daa9`;
bukan memaksakan nilai 72 entri dari retry terdahulu.

**CasaOS tidak teramati crash/restart dalam jendela retry ini:** PID **2951606**,
`NRestarts=0`, start **17:18:57 WIB** tetap sama; 61 entri journal sejak baseline
hingga verifikasi akhir tidak memuat marker fatal/exit/restart baru. Ini bukan
hasil loop observasi 30 menit terpisah; loop tersebut tidak disentuh.

Bukti root-only `/var/backups/rast-storage-retry6-swm0652z/` (**0700**, seluruh
file **0600**): `baseline.json`, `pre-h3-checks.json`, `h3-enable.json`,
`h3-verification.json`, `h4-handshakes.json`, `h5-login-response.json`,
`h5-response-alist.json`, `h5-failure.json`, `rollback.json`, dan
`post-rollback-verification.json`. Tidak ada raw body, Compose, `.env`,
kredensial, cookie atau token di bukti. **Setup belum selesai; berhenti menunggu
instruksi berikutnya.**

## Retry helper 5: H3-H4 lolos, H5 gagal dan rollback

**5 Desember 2026, 09:09-09:17 WIB.** Pengguna menyetujui retry dengan
baseline CasaOS baru, jendela eksklusif (PC Windows mati), enable-at-boot H3,
dan login fresh khusus H5. Hasil keseluruhan **FAIL pada gate H5; rollback
PASS**. Setup helper belum selesai; sembilan mapping native belum tervalidasi.

### Pelaksanaan gate

| Gate | Hasil dan bukti |
|---|---|
| **H1** | Baseline fresh 09:09:00 WIB: **0 koneksi established** ke `:8720`; `storage_operations=0`, `managed_mounts=0`; 10 container/7 running. CasaOS PID **2554887**, `NRestarts=24`, start **08:55:20 WIB**, cocok dengan baseline yang diotorisasi. Inventaris mencakup hash executable/config/fstab/Samba/unit, identitas/grup, metadata direktori, container, dan mountinfo host/web. |
| **H2** | Prasyarat direktori/identitas lolos tanpa perubahan membership atau permission: web `rast` UID **996**, grup `rast` GID **986**; pemilik direktori data cocok dengan peer yang akan dihasilkan. Pemeriksaan baseline ulang sebelum H3 seluruhnya lolos. |
| **H3** | `sudo /usr/local/bin/rast --config /etc/rast/rast.toml storage enable` sukses pada **09:13:32 WIB**. Unit managed ditulis, enabled saat boot dan active/running, PID **2570223**, `NRestarts=0`. Proses UID root; `/proc/2570223/exe` cocok dengan biner live SHA-256 `f6564494a86f72c8db42b77bef9349a276a9e0d7a85ccb9e3c46d6db369a689d`. Environment allowlist: `RAST_STORAGE_HELPER_PEER_USER=rast`, `RAST_BACKUP_DIR=/var/lib/rast/backups`, tanpa override socket. Parent `/run/rast-storage` **0750 root:rast**; socket **0660 root:rast**. `rast.service` tidak direstart. |
| **H4** | `storage status` root **exit 0**, user web `rast` **exit 0**, keduanya `on (rast-storage-helper.service, version 0.11.0)`. Caller `nobody` ditolak (**exit 1**). Baseline selain penambahan helper tetap cocok setelah handshake. |
| **H5** | Login baru khusus jendela ini **HTTP 200** pada **09:16:33 WIB**, cookie hanya di memori, tanpa sesi Docker. App pertama **`alist`** diverifikasi melalui metadata filename tidak memiliki Compose lokal di `/DATA/AppData/alist`, tetapi memiliki sumber native `/var/lib/casaos/apps/alist/docker-compose.yml`. GET `/api/admin/storage/casaos/apps/alist` mengembalikan **bukan HTTP 200**; gate langsung gagal sebelum validasi mapping dan sebelum ekspansi ke delapan app lain. |
| **H6** | **Tidak tercapai** sebagai gate sukses setup. Perbandingan preservasi penuh dilakukan setelah rollback, bukan dilabeli sebagai PASS H6. |

**Batas bukti kegagalan H5:** harness memeriksa status sebelum menyimpan ringkasan
mapping dan tidak mempersist kode numerik HTTP untuk cabang gagal. Karena proses
sudah keluar, kode numerik dan penyebab respons tersebut **tidak tersedia** dari
bukti yang tersimpan. Tidak ada klaim bahwa kegagalan berasal dari permission,
helper, mapping native, atau autentikasi. Body respons mentah, Compose dan `.env`
tidak dicetak atau disimpan. Tidak ada login kedua atau pengulangan GET setelah
gate gagal. Kekurangan instrumentasi ini harus diperbaiki pada rencana retry
berikutnya agar setiap respons mencatat **status numerik dan ringkasan error
allowlist yang disanitasi sebelum evaluasi gate**, tanpa menyimpan body mentah.

### Rollback dan preservasi

- Sebelum rollback, pemeriksaan ulang memastikan **0 koneksi established** dan
  `storage_operations=0`. `storage disable` **exit 0**, selesai **09:16:34 WIB**:
  helper berhenti, unit managed dan enable-at-boot dihapus, status kembali
  **not-found/inactive/dead, MainPID=0**; parent/socket runtime kembali tidak ada.
  Tidak ada unmount, penghapusan trees/database, atau perubahan fstab/SMB.
- Verifikasi pascarollback **09:17:43 WIB: 22/22 pemeriksaan PASS**. Seluruh hash
  baseline, metadata direktori/identitas/grup, mountinfo host/web dan container
  cocok. Web tetap PID **2420891**, `NRestarts=0`; worker tetap PID **2420789**,
  `NRestarts=0`, disabled saat boot. `storage_operations` dan `managed_mounts`
  tetap **0 row**. Sepuluh container beserta ID/status/image/StartedAt/RestartCount
  identik; tujuh tetap running.
- Mountinfo web tetap **72 entri**, SHA-256
  `51e55a7d4233f39526f87edfabcae2a982047cd457e35c55600d4edb9c81b0fd`.
- **CasaOS tidak teramati crash/restart selama retry ini:** PID **2554887**,
  `NRestarts=24`, start **08:55:20 WIB** tetap sama. Filter 228 entri journal
  sejak 09:09:00 hingga verifikasi akhir tidak menemukan marker fatal/exit/restart
  baru. Ini hanya temuan pada jendela tersebut, bukan bukti bug heap sudah hilang.
- Tidak ada POST import/adopt/install/handover/lifecycle, perubahan konfigurasi
  RAST, restart web, operasi mount/format/partisi, atau global prune.

Bukti root-only: `/var/backups/rast-storage-retry5-1h3y22ec/` (**0700**,
seluruh file **0600**): `baseline.json`, `pre-h3-checks.json`, `h3-enable.json`,
`h3-verification.json`, `h4-handshakes.json`, `h5-login-result.json`,
`h5-failure.json`, `rollback.json`, dan `post-rollback-verification.json`.
Bukti login hanya status HTTP dan flag sesi fresh, bukan kredensial/cookie/token.
Tidak ada ringkasan mapping sukses karena gate app pertama gagal.

**Status akhir:** Docker tetap aktif seperti hasil retry Docker #3; storage
helper kembali tidak terpasang. Jangan retry atau memperluas scope otomatis.

## Retry helper 4: quiescence lolos, berhenti sebelum H3 karena crash CasaOS

**Hasil 5 Desember 2026: STOP sebelum H3; helper belum dipasang.** Setelah
pengguna mematikan PC Windows dan menetapkan jendela UI eksklusif, pemeriksaan
langsung tidak lagi menemukan koneksi established ke `192.168.100.40:8720`.
H1/H2 lolos pada baseline fresh **08:37:36–08:37:37 WIB**. Aktivasi belum
langsung dilakukan karena otorisasi login khusus H5 masih ditunggu; tidak
ada kredensial/sesi Docker yang dipakai ulang. Setelah pengguna memberikan
otorisasi H5, pemeriksaan ulang sebelum H3 menemukan crash CasaOS baru.
Sesuai aturan berhenti saat gagal/terganggu, agen tidak mengganti baseline
secara diam-diam dan tidak menjalankan H3-H6.

### Baseline dan drift yang terverifikasi

| Layanan | Baseline 08:37 WIB | Pemeriksaan 08:56–08:57 WIB |
|---|---|---|
| `rast.service` | PID **2420891**, NRestarts **0**, mulai **06:10:12 WIB** | Identik; tidak direstart |
| `rast-worker.service` | PID **2420789**, NRestarts **0**, mulai **06:10:11 WIB** | Identik; tetap active, disabled saat boot |
| `casaos.service` | PID **2482265**, NRestarts **23**, mulai **07:24:35 WIB** | PID **2554887**, NRestarts **24**, mulai **08:55:20 WIB** |
| `rast-storage-helper.service` | not-found/inactive, PID **0** | Identik; pemasangan/start tidak dicoba |

Journal `casaos.service` merekam urutan berikut pada **08:55:20 WIB**:

```text
casaos[2482265]: fatal error: found pointer to free object
casaos.service: Main process exited, code=exited, status=2/INVALIDARGUMENT
casaos.service: Failed with result 'exit-code'.
casaos.service: Scheduled restart job, restart counter is at 24.
Started casaos.service - CasaOS Main Service.
```

**CasaOS masih crash.** Kejadian ini mendahului pemasangan helper dan login
H5, sehingga tidak merupakan bukti kegagalan helper atau akibat aktivasi
helper. Dampaknya pada retry ini adalah perubahan baseline layanan sebelum
H3; handshake dan mapping belum diuji. Identitas **2482265/23** tetap benar
sebagai baseline historis 08:37, bukan identitas live setelah 08:55:20.

### Preservasi dan bukti

Pemeriksaan read-only **08:57:10 WIB** membandingkan field baseline tersimpan:

- Tetap **10 container / 7 running**; ID, nama, state, image ID, `StartedAt`,
  dan `RestartCount` seluruh container identik.
- `storage_operations=[]` dan `managed_mounts=[]` melalui SQLite read-only
  dengan `query_only=ON`; tidak ada perubahan row.
- Hash biner, konfigurasi RAST, fstab, unit/drop-in web/worker dan file Samba
  yang tercatat, metadata path, identitas serta membership grup tetap sama.
- Hash mountinfo host dan namespace web tetap identik; baseline web **72 entry**.
- Koneksi established ke port **8720** tetap **0**. Pemblokir Windows sebelumnya
  tidak ditemukan; penghentian kali ini bukan kegagalan gate koneksi.
- **13 pemeriksaan preservasi cocok; satu berbeda: identitas CasaOS.** Ini
  pemeriksaan penghentian sebelum H3, **bukan klaim H6 PASS**.

Bukti root-only di `/var/backups/rast-storage-retry4-jzn96rdz/`:
`baseline.json` dan `pre-h3-stop-verification.json`; direktori **0700**, file
**0600**. Bukti hanya berisi metadata allowlist dan marker journal crash,
bukan respons API mentah, Compose, `.env`, password, cookie, atau token.

**Rollback tidak diperlukan:** tidak ada `storage enable`, unit/helper baru,
atau perubahan privileged yang harus dibatalkan; `storage disable` tidak
dijalankan. H4/H5 tidak dicoba dan tidak ada login menggunakan kredensial
H5. Tidak ada POST import/adopt/install/handover/lifecycle, restart web,
mount/unmount, perubahan fstab/SMB, atau penghapusan tree/database. Checklist
helper dan mapping sembilan app tetap terbuka. Retry berikutnya memerlukan
baseline fresh dengan identitas CasaOS aktual dan quiescence yang diperiksa
ulang; tidak ada retry otomatis.

## Retry helper 08:19 WIB masih terblokir koneksi klien Windows

**Hasil 5 Desember 2026: BLOCKED H1; H2-H6 tidak dijalankan.** Pengguna
mengonfirmasi `192.168.100.115` adalah PC Windows mereka, tab dashboard sudah
ditutup, dan jendela UI eksklusif berlaku. Gate tetap diperiksa langsung.
Pada **08:18:55 WIB**, `ss` menemukan koneksi **ESTABLISHED** dari
**192.168.100.115:60548** menuju **192.168.100.40:8720**, proses `rast` PID
**2420891**, fd **11**. Port sumber berbeda dari koneksi **60812** pada retry
sebelumnya. Koneksi ini tidak membuktikan adanya mutasi storage, tetapi cukup
untuk menggagalkan gate eksplisit pengguna; tidak ada upaya memutusnya atau
memaksa aktivasi. Koneksi yang sama masih ada pada baseline **08:19:13 WIB**.

### Baseline fresh dan pemeriksaan preservasi

Baseline diambil ulang dari nol, bukan menyalin baseline 08:09. Identitas
CasaOS dibaca langsung dan sesuai koreksi `ec04fdb`:

| Layanan | MainPID | NRestarts | Status / waktu mulai |
|---|---|---|---|
| `rast.service` | **2420891** | **0** | active/running, **06:10:12 WIB** |
| `rast-worker.service` | **2420789** | **0** | active/running, **06:10:11 WIB** |
| `casaos.service` | **2482265** | **23** | active/running, **07:24:35 WIB** |
| `rast-storage-helper.service` | **0** | **0** | not-found/inactive; belum terpasang |

- `storage_operations=[]` dan `managed_mounts=[]`: **0 operasi in-flight**;
  SQLite dibaca dengan `mode=ro` dan `PRAGMA query_only=ON`.
- Container **10 total / 7 running**. Pemeriksaan **08:19:35 WIB** terhadap
  baseline **08:19:13 WIB**: metadata container termasuk StartedAt/RestartCount,
  state keempat layanan di atas, hash executable/config/fstab/Samba baseline,
  mountinfo shell, dan kedua tabel storage semuanya tidak berubah.
- Metadata path, akun, unit/drop-in/socket dicatat ulang. Fingerprint tambahan
  file konfigurasi CasaOS dan drop-in hanya menyimpan hash/metadata, bukan isi.
  Mount namespace web PID **2420891** dicatat terpisah (**72 entri**).
- Config tetap `docker_enabled=true`. Tidak ada restart web, perubahan
  membership/permission, start/enable helper, login, atau GET mapping native.
  Tidak ada respons mentah, Compose, `.env`, atau nilai environment aplikasi
  yang dicetak/disimpan.

H2-H6 tidak dicoba; H6 belum dapat dinyatakan PASS dan checklist helper tetap
belum selesai. Tidak ada aktivasi yang perlu di-rollback, sehingga
`storage disable` tidak dijalankan. Agen berhenti dan tidak retry otomatis.

Bukti baru: `/var/backups/rast-storage-h1-20261205-a2vm99ze/`, direktori
**0700**, file **0600**, berisi `baseline.json` dan `fresh-h1-recheck.json`.
Sumber koneksi yang perlu diperiksa operator: **192.168.100.115:60548**.

## Retry helper 08:09 WIB berhenti pada koneksi established

**Hasil 5 Desember 2026: BLOCKED H1; H2-H6 tidak dijalankan.** Pengguna
menjamin jendela UI eksklusif sebagai operator, tetapi mensyaratkan pemeriksaan
fresh dan berhenti jika ada koneksi established. Pemeriksaan langsung pada
**08:09:20 WIB**, bukan hasil VM atau baseline 07:23, menemukan:

| Sumber klien | Tujuan listener | Status | Proses server |
|---|---|---|---|
| **192.168.100.115:60812** | **192.168.100.40:8720** | **ESTABLISHED** | `rast`, PID **2420891**, fd **23** |

Perintah pemeriksaan: `sudo ss -Htnp state established '( sport = :8720 )'`.
Koneksi yang sama masih tercatat dalam baseline baru **08:09:35 WIB**.
Keberadaan koneksi tidak membuktikan pengguna sedang melakukan mutasi storage;
namun koneksi itu melanggar gate eksplisit retry ini. Agen tidak memutus koneksi,
memasang firewall, atau menunggu lalu mencoba aktivasi otomatis.

### Baseline fresh dan batas eksekusi

Inventaris H1 diambil ulang dari host: metadata path/unit/drop-in/socket dan
akun web, hash executable/konfigurasi/fstab/Samba, operasi storage dan desired
mount metadata, mountinfo, serta metadata container. Fingerprint tambahan
konfigurasi CasaOS dan drop-in disimpan tanpa isinya. Perbandingan retry ini
merujuk baseline 08:09; koreksi identitas CasaOS dijelaskan di bawah.

- `storage_operations=[]`, `managed_mounts=[]`, sehingga **0 operasi in-flight**.
  Pembacaan SQLite memakai `mode=ro` dan `PRAGMA query_only=ON`.
- Helper masih **not-found/inactive**, PID **0**, NRestarts **0**; tidak ada
  pemasangan, enable-at-boot, start, atau rollback helper yang dijalankan.
- RAST tetap PID **2420891**, worker **2420789**, CasaOS MainPID **2482265**;
  NRestarts masing-masing **0 / 0 / 23**. CasaOS mulai **07:24:35 WIB**.
  Web tidak direstart dan `docker_enabled=true` tidak diubah.
- Container tetap **10 total / 7 running**. Pemeriksaan **08:10:02 WIB** terhadap
  baseline **08:09:35 WIB** mengonfirmasi metadata container termasuk
  StartedAt/RestartCount, layanan RAST/worker/helper, hash baseline, dan
  mountinfo shell identik; kedua tabel storage tetap kosong.
- Namespace shell **56 entri** dan namespace web **72 entri** dicatat terpisah.
  Pemeriksaan ini bukan H6 dan tidak memvalidasi akses user web ke helper.

**Koreksi baseline CasaOS berdasarkan verifikasi journal independen oleh
operator:** catatan retry sebelumnya keliru memakai PID pra-crash **2367609**,
NRestarts **22**. PID tersebut jatuh karena crash `bad pointer` pada
**07:24:35 WIB**, sebelum retry helper 08:09. Ini crash **ke-45 berkode 2** sejak
**30 November 2026**, dan **ke-10 bad pointer**. Baseline CasaOS yang benar untuk
retry ini adalah MainPID **2482265**, NRestarts **23**, start **07:24:35 WIB**.
Angka lama dalam bukti lokal retry tidak boleh dipakai untuk menyimpulkan
state CasaOS 08:09. Koreksi ini hanya mengubah dokumentasi, bukan file bukti
atau state host; tidak ada pemeriksaan journal ulang atau retry helper.
Catatan historis Docker dan H1 07:23 yang mendahului crash tetap berlaku.

Tidak ada login, GET mapping native, POST mutasi, perubahan permission/group,
atau pembacaan sumber native/Compose/`.env`/environment proses. H2-H6 harus
menunggu pemeriksaan H1 baru yang lolos; tidak ada retry otomatis.

Bukti root-only baru: `/var/backups/rast-storage-h1-20261205-8zk2cotq/`,
direktori **0700**, file **0600**, berisi `baseline.json` dan
`fresh-h1-recheck.json`. Kredensial, cookie, Compose, `.env`, dan respons sumber
native tidak disimpan. Operator perlu mengidentifikasi koneksi dari
**192.168.100.115:60812** sebelum jendela retry berikutnya.

## Setup storage helper berhenti pada H1: quiescence belum terjamin

**Hasil 5 Desember 2026, 07:23 WIB: BLOCKED pada gate H1; helper tidak
dipasang, diaktifkan saat boot, atau dijalankan.** Pengguna sudah mengizinkan
H1-H6 beserta rollback dan efek enable-at-boot H3. Persetujuan itu tidak
menghapus gate quiescence: jika permintaan storage baru tidak dapat dicegah,
helper tidak boleh dinyalakan. Rencana historis berada di seksi berikutnya.

### Temuan dan baseline read-only

- Pada 07:21 WIB, listener web `192.168.100.40:8720` masih aktif dengan tiga
  koneksi TCP established dari klien LAN lain. Pada snapshot 07:23:06 WIB,
  satu koneksi tersebut masih established. Ini **bukan bukti ada mutasi
  storage**, tetapi akses masuk belum dibatasi selama jendela helper.
- Pemeriksaan kode tidak menemukan kontrol admission/maintenance khusus
  storage yang dapat diterapkan pada proses web berjalan. Belum ada mekanisme
  atau koordinasi operator yang menjamin permintaan mutasi baru tidak masuk.
  Memeriksa antrean kosong saja tidak menutup race setelah helper aktif.
- `storage_operations` dan `managed_mounts` masing-masing **0 row**, dibaca
  menggunakan koneksi SQLite `mode=ro` dan `PRAGMA query_only=ON`.
  Tidak ada row operasi atau desired mount yang diubah.
- `rast.service` tetap active/running, PID **2420891**, NRestarts **0**,
  mulai **06:10:12 WIB**. Akun web `rast` UID **996**, GID **986**, hanya grup
  `rast`. Data directory `/var/lib/rast` dimiliki UID/GID **996:986**.
- `rast-worker.service` tetap active/running, PID **2420789**, NRestarts **0**,
  mulai **06:10:11 WIB**, unit tetap disabled saat boot.
- Helper `LoadState=not-found`, MainPID **0**, NRestarts **0**, inactive;
  unit, drop-in, parent runtime, dan socket helper belum ada.
- Baseline container **10 total / 7 running**. Metadata ID, status, StartedAt,
  RestartCount, dan image ID disimpan tanpa membaca environment container.
- Mountinfo shell **56 entri**; namespace proses web **72 entri**. Bukti
  menyimpan identitas/flag mount shell dan fingerprint namespace web,
  bukan klaim bahwa kedua namespace sama.
- SHA-256 executable `/usr/local/bin/rast`:
  `f6564494a86f72c8db42b77bef9349a276a9e0d7a85ccb9e3c46d6db369a689d`.
  SHA-256 `/etc/rast/rast.toml`:
  `3c90b61120eaa3687e1fdc7fc171453f6aab689617688bd6663b35313deef9d5`.
  `docker_enabled=true` tetap dipertahankan dari retry Docker yang lolos.
- Metadata path, unit/drop-in, akun, hash fstab/konfigurasi Samba, dan konfigurasi
  RAST dicatat tanpa menampilkan isi rahasia. Path statis yang diamati tersedia;
  ini hanya inventaris H1, **bukan kelulusan gate identitas/permission H2**.

### Batas eksekusi dan preservasi

**H2-H6 tidak dijalankan.** Tidak ada `storage enable`, `storage status`,
login baru, GET mapping native, installer, perubahan permission/group,
`daemon-reload`, restart web, aturan firewall, atau pemutusan koneksi klien.
Tidak ada pembacaan sumber native, Compose, `.env`, atau environment proses.
Rollback helper tidak diperlukan karena pemasangan/start belum terjadi;
`storage disable` juga tidak dijalankan terhadap state yang belum dipasang.

Pemeriksaan ulang read-only pada **07:23:45 WIB** mengonfirmasi layanan
RAST/worker/helper/CasaOS tidak berubah, seluruh 10 container memiliki metadata
identik termasuk StartedAt/RestartCount, hash konfigurasi/fstab/Samba/biner dan
mountinfo shell identik, serta kedua tabel storage tetap kosong. CasaOS tetap
PID **2367609**, NRestarts **22**. Pemeriksaan ini bukan H6 dan tidak membuktikan
handshake/mapping, adopsi, mount, SMB, autostart, atau cutover.

Bukti lokal root-only: `/var/backups/rast-storage-h1-20261205-gqe2k1n0/`,
direktori **0700**, file **0600**, berisi `baseline.json` dan
`h1-preservation-recheck.json`. Tidak ada kredensial/cookie, source native,
Compose, atau nilai environment yang disimpan di bukti atau git.

**Syarat melanjutkan:** tetapkan jendela quiescence bersama operator atau scope
kontrol ingress sementara yang terverifikasi, termasuk pemulihannya, tanpa
restart web. Menutup satu tab saja atau melihat antrean kosong belum menjamin
semua producer berhenti. Setelah quiescence terjamin, ulangi baseline H1 lalu
jalankan gate H2 sebelum aktivasi H3. Tidak ada retry helper otomatis.

## Rencana setup storage helper native CasaOS — catatan rencana awal

> Status dan larangan eksekusi di bawah adalah catatan historis saat rencana
> disusun, bukan status live terbaru. H1-H6 termasuk enable-at-boot kemudian
> diotorisasi pada 5 Desember 2026 dan **PASS pada retry #7** (21:38-21:40 WIB)
> menggunakan kandidat utama `prowlarr` dari scan `95c47cc`; helper tetap aktif
> dan enabled saat boot. Lihat
> [hasil retry #7](#retry-helper-7-h1-h6-pass-dengan-gate-h5-prowlarr-5-desember-2026-2138-2140-wib).

**Hanya rencana, membutuhkan persetujuan terpisah.** Otorisasi Docker tidak
meliputi storage helper. Tidak ada pemasangan/start/enable helper, perubahan
konfigurasi storage/SMB, impor/adopsi/handover, mount/unmount, format, partisi,
atau backup data yang dieksekusi. Target awal jendela mendatang hanya
konektivitas helper dan pembacaan/mapping native yang terbatas. Kegagalan
Docker di atas tidak boleh dipakai sebagai alasan memperluas tindakan.

### Komponen, identitas, dan risiko hak akses

- Biner Linux `/usr/local/bin/rast` yang sama memuat CLI `storage enable`,
  `storage disable`, `storage status`, dan subcommand internal `storage helper`.
  Tidak diperlukan executable helper terpisah atau Docker worker untuk jalur
  baca sumber native. Referensi: `src/main.rs:156–170,608–646`.
- Generator membuat `/etc/systemd/system/rast-storage-helper.service`, hanya
  mau menimpa unit berpenanda `# Managed by RAST`, dan memilih
  `/usr/local/bin/rast` bila tersedia. **Memanggil enable dari biner kandidat
  lain tidak menjamin kandidat itu yang dijalankan unit.**
- Unit menjalankan `rast storage helper` sebagai **root** (tanpa `User=`),
  `Type=simple`, `After=local-fs.target`, `Restart=on-failure`, `RestartSec=2`,
  `KillMode=control-group`, dan `TimeoutStopSec=10`. Environment menyuplai
  `RAST_STORAGE_HELPER_PEER_USER` dan `RAST_BACKUP_DIR=<data_dir>/backups`.
  Unit tidak meneruskan argumen `--config` atau socket kustom; konsistensi
  path/default/override perlu diperiksa sebelum aktivasi.
- Peer dihasilkan dari pemilik **non-root direktori data yang dikonfigurasi**,
  dengan fallback akun `rast`, bukan langsung dari `User=` unit web. Konfirmasi
  terhadap identitas aktual adalah gate wajib; jangan sekadar mengasumsikan
  UID/GID. Pada pengukuran Docker, user web UID 996/grup `rast` GID 986.
- Socket default `/run/rast-storage/helper.sock`; override
  `RAST_STORAGE_HELPER_SOCKET` dapat berlaku berbeda pada client dan daemon.
  Parent dipersiapkan/chown menjadi `root:<primary-gid-peer>` mode **0750**,
  socket `root:<primary-gid-peer>` mode **0660**. Socket lama dapat diganti,
  tetapi existing non-socket ditolak. `SO_PEERCRED` menerima UID peer yang
  ditentukan **atau UID 0**, bukan seluruh anggota grup.
- Sandbox unit mencakup `NoNewPrivileges`, `PrivateTmp`, `ProtectSystem=full`,
  proteksi home/hostname/kernel/cgroup, address family AF_UNIX, `/DATA`
  read-only, dan pengecualian writable Samba serta direktori backup.
  **Tidak ada mode protokol read-only, capability bounding set, atau
  PrivateDevices pada unit hasil generator ini.** Peer yang sah tetap dapat
  meminta operasi disk, filesystem, mount/unmount, SMB, dan backup. Perlindungan
  `/DATA` pada namespace helper bukan bukti bahwa seluruh operasi helper aman
  atau mount namespace/propagation sudah tervalidasi.

Rujukan komponen: `src/host_storage/unit.rs:21–96,124–178`,
`src/host_storage/daemon.rs:245–266,2075–2125`,
`src/host_storage/protocol.rs:13–18,39–57,52–169`, dan
`src/host_storage/policy.rs:1–23`.

### Tahapan yang diusulkan dan gate sebelum lanjut

| Tahap | Aksi sesudah persetujuan baru | Verifikasi / kondisi berhenti |
|---|---|---|
| **H1 — Scope, quiescence, dan baseline** | Setujui jendela terpisah untuk helper saja; inventaris read-only unit/drop-in/socket/config/data-dir owner, akun web, hash executable, storage operation IDs/states, desired mount metadata, mountinfo, container, konfigurasi dan metadata permission. Operator mencegah permintaan storage baru selama jendela. | Tidak ada operasi mutasi in-flight atau producer aktif yang dapat mengirim permintaan istimewa. Jika tidak dapat dijamin, **jangan start helper**. Tidak membaca dump sumber native/environment, tidak mengubah row mount/jobs, dan tidak menjalankan installer/update atau restart web. |
| **H2 — Prasyarat direktori/identitas** | Periksa identitas yang akan dipilih generator, akses akun web, absence/presence helper lama, dan kesesuaian socket default/override. Periksa `/etc/systemd/system`, `/etc/samba`, `/var/lib/samba`, `/DATA`, serta `<data_dir>/backups`. | Direktori yang dirujuk sandbox harus sudah tersedia dan permission-nya tepat; generator tidak otomatis menyediakan Samba/path statis tersebut. Jika paket/path kurang, berhenti dan minta scope terpisah, bukan langsung menginstal/chmod/membuatnya. Existing helper/unit non-RAST memerlukan rencana preservasi tersendiri. |
| **H3 — Pemasangan dan start terbatas** | **Usulan perintah, bukan untuk dijalankan pada sesi ini:** `sudo /usr/local/bin/rast --config /etc/rast/rast.toml storage enable`, setelah path konfigurasi dan biner diverifikasi. | Perintah ini **bukan preview**: menulis unit, daemon-reload, **enable-at-boot**, dan start/restart bila diperlukan; persetujuan harus mencakup efek boot tersebut. Poll status dapat gagal setelah pemasangan/start sudah terjadi. Segera periksa unit, proses/root, hash executable, restart count, environment peer/backup yang relevan, metadata parent/socket dan journal tanpa mencetak rahasia. Jangan restart `rast.service`. |
| **H4 — Handshake read-only** | Jalankan `rast --config <konfigurasi-terverifikasi> storage status` sebagai root **dan** akun layanan web yang diizinkan. Operasi protokol `status` hanya memeriksa OK/versi. | Kedua caller menerima status/versi yang sesuai; sukses sebagai root saja tidak membuktikan akses user web. Periksa mode 0750/0660, grup, dan UID peer; uji UID lain harus tidak mendapat respons sukses. Jangan mengubah membership atau melemahkan permission untuk meluluskan gate. |
| **H5 — Mapping native read-only** | Dengan sesi terautentikasi baru yang diotorisasi untuk jendela tersebut, pilih satu app native yang scan AppData-nya **tidak memiliki Compose lokal**, lalu GET `/api/admin/storage/casaos/apps/{app}`. Tidak memakai ulang kredensial tes Docker ini. | Branch tersebut membaca sumber native melalui helper, bukan Compose-inspect Docker. Harus tidak ada mappingError dan metadata mapping cocok dengan path native/app yang dipilih. Tidak ada app/sesi yang cocok berarti gate blocked. Tidak ada POST import/adopt/install/handover/lifecycle. Setelah gate satu app lolos, perluas pembacaan ke sembilan app hanya dalam scope yang disetujui. |
| **H6 — Preservasi dan keputusan** | Bandingkan ulang seluruh baseline, termasuk mount identity/flags, fstab/SMB/config hashes, service/container StartedAt/restart count, serta operasi storage. | Tidak ada mutasi tak diharapkan. Hasil hanya membuktikan handshake/mapping; bukan kelulusan adopsi, mount, SMB, autostart, atau cutover. Error/penurunan performa memicu stop/rollback yang disetujui, bukan retry otomatis. |

`storage status` memakai Status dengan timeout koneksi client tiga detik.
Mapping native memakai operasi read-only `casaos-adoption-source`, membaca
`docker-compose.yml` dan `.env` opsional secara bounded/no-follow dengan
pemeriksaan owner di `/var/lib/casaos/apps/<app>`. Mapper mengekspos nama
variabel, bukan nilainya. Jangan mencetak/menyimpan respons sumber mentah,
Compose, atau `.env`. Penolakan sumber tidak aman adalah gate gagal, **bukan**
izin chmod, menyalin ulang, atau staging file asli. Rujukan:
`src/host_storage/client.rs:99–108,303–325`,
`src/api/host_storage.rs:1526–1574`,
`src/host_storage/casaos_source.rs:18–45,61–111`, dan
`src/host_storage/casaos_mapping.rs:16–66`.

### Perbedaan penting startup helper dan startup web

Review sumber menunjukkan startup daemon helper root hanya mempersiapkan
identitas/socket/signal dan melayani request typed; ia **tidak** membaca antrean
job, me-replay mutasi, menghasilkan/reconcile unit `.mount`, atau otomatis
memasang desired mounts. Ini berbeda dari `storage enable`, yang menulis
unit `.service` dan mengubah state systemd.

Sebaliknya, startup **web server** memanggil `reconcile_on_startup`: unfinished
operations ditandai failed/interrupted, lalu desired-mounted rows dengan
device hadir tetapi belum mounted dapat menghasilkan **job mount baru**.
Karena itu rencana helper tidak memasukkan restart web. Bahkan tanpa restart,
producer/user aktif yang sah dapat mengirim operasi begitu socket tersedia;
quiescence H1 wajib. Installer/update juga dapat me-restart helper yang aktif
dan tetap di luar jendela ini. Rujukan: `src/main.rs:1026–1033`,
`src/host_storage/jobs.rs:2121–2197`, dan `installer/install.sh:1323–1331`.

### Rollback helper yang diusulkan — belum diotorisasi/dijalankan

Jika helper benar-benar baru dipasang dalam jendela mendatang, usulan
`sudo /usr/local/bin/rast --config <konfigurasi-terverifikasi> storage disable`
akan stop/disable/menghapus unit **RAST-managed**. Jika helper sudah ada
sebelumnya, pulihkan state unit/enabled/running yang dicatat, bukan menghapusnya
secara indiscriminatif. Konfirmasi quiescence lagi sebelum stop agar tidak
memutus operasi disk yang sedang berlangsung.

Stopping helper sengaja **tidak meng-unmount filesystem**. Jangan menghapus
backup/runtime/data trees/database, mengubah fstab/SMB, menjalankan inverse
format/partition/mount, atau mencoba restore data otomatis. Jika ditemukan
mutasi tak terduga, hentikan perluasan tindakan dan laporkan kebutuhan
pemulihan secara terpisah. Cek mount dan fingerprint tetap sama setelah
rollback; pemasangan helper tidak sama dengan jaminan kemampuan rollback data.

## Retry integrasi Docker berhenti pada baseline — 5 Desember 2026

**Status akhir: PREFLIGHT FAILED / tidak ada aktivasi.** Pengguna mengizinkan
retry dengan acceptance gate Langkah 7 yang diperbaiki pada **04:18 WIB**:
`dockerAvailable=true` **dan persis**
`dockerReason="docker worker is reachable"`. Nilai false atau reason lain tetap
merupakan kegagalan dan mengharuskan rollback. Tidak ada syarat lain yang
dilonggarkan. Retry berhenti pada baseline baru **04:24:54 WIB**, sebelum
worker/start, perubahan flag, restart server, atau login API. Semua waktu WIB.

### Instalasi yang diperiksa dan pembandingan baseline

Pemeriksaan read-only pada **04:21:35 WIB** mengonfirmasi instalasi lama masih
ada: `rast-worker` UID **994**, primary group `rast` GID **986**, supplementary
group `docker`; user web `rast` UID **996** tetap hanya grup `rast`, tanpa
Docker. Unit dan drop-in UID peer 996 masih ada, dengan hash identik percobaan
pertama. Tidak ada akun/unit/drop-in yang dibuat ulang, enable-at-boot,
`daemon-reload`, atau perintah start yang dijalankan pada retry ini.

Baseline baru diambil dan disimpan, lalu dibandingkan terhadap bukti
03:55 dan state RAST pascarollback yang sudah direkam. Hasil perbandingan:

| Pemeriksaan terhadap bukti sebelumnya | Hasil |
|---|---|
| Layanan selain RAST: PID/state/start time/restart count | Sama dengan 03:55. |
| RAST: PID/state/start time/restart count | Sama dengan bukti pascarollback: PID **2334003**, active/running, NRestarts 0. Perubahan sah dari PID sebelum percobaan pertama tidak dianggap anomali baru. |
| Seluruh metadata container | **Berbeda:** dua container lama hilang; tidak ada container baru. Total kini **10**, bukan 12. Seluruh field pada 10 container yang masih ada identik dengan baseline lama. |
| Mountinfo host | Identik. |
| Hash konfigurasi RAST/CasaOS/Samba/fstab | Identik. |
| Nama top-level `/DATA/AppData` | Identik. Ini bukan checksum rekursif data aplikasi. |
| Inventaris image | **Berbeda:** dua image lama hilang; tidak ada image baru. |

Perbedaan tersebut memicu error harness **sebelum** tahap aktivasi:

```text
New baseline differs from approved 03:55/rollback evidence
```

Tidak ada penggantian baseline secara diam-diam. Snapshot baru tidak
dianggap membatalkan kewajiban membandingkan dan menindaklanjuti selisih
dengan baseline lama. RAM tersedia saat pengambilan baseline **3687 MiB**,
load1 **0.257**, memory full PSI avg10 **0.0**; kegagalan ini bukan alarm
ambang memori dari harness.

### Selisih persis dan bukti event historis

Pembacaan `docker events` dilakukan **read-only**, dibatasi waktu
03:55:55–04:24:55 dan event destroy/delete/untag; hanya ID, tipe aksi dan
waktu relevan yang disimpan, bukan seluruh label/event attributes.

| Objek yang sudah tidak ada | Keadaan pada baseline 03:55 | Event yang ditemukan |
|---|---|---|
| Container `9router-go`, ID `4c56ef3ce482a7518695ac050b41bccf2dcba46b774e1acf07e308dc3844f3c9` | exited, Running=false, RestartCount=0 | `destroy` pada **04:19:01**. |
| Container `obsidian`, ID `d22b7385e8cb7e2c65bc3bfc74add616f428365dfa093e4f389bf10241af02f7` | exited, Running=false, RestartCount=0 | `destroy` pada **04:19:17**. |
| Image `9router-go:latest`, digest `sha256:95e83760edbc2ed0248e976c0ab50887728fd4035adef2838009b13021d86828` | Ada di inventaris lama. | `untag` dan `delete` pada **04:19:30**. |
| Image `lscr.io/linuxserver/obsidian:latest`, digest `sha256:ed9e6042c95b1fff9f11d3dcf5ec3c8b98fd725124a1621b8d63bb725b5819ea` | Ada di inventaris lama. | `untag` dan `delete` pada **04:19:30**. |

Event tersebut mendahului pemeriksaan host retry 04:21:35 serta eksekusi
harness 04:24:54. Tidak ada perintah penghapusan container/image/prune dari
retry ini. **Identitas pemanggil atau penyebab penghapusan tidak dapat
ditetapkan dari event yang dikumpulkan; tidak diatribusikan kepada pengguna,
CasaOS, atau proses tertentu.** Kedua container yang hilang memang sudah
berhenti pada baseline lama; ini tidak dilaporkan sebagai matinya dua
workload running saat retry.

### Gate yang belum dijalankan dan state akhir

- **Baseline baru:** gagal karena perbedaan container/image di atas.
- **Start worker dan handshake:** tidak dijalankan setelah gate gagal.
- **Set flag/restart RAST:** tidak dijalankan. Flag tetap **false**.
- **Login dan GET Langkah 7:** tidak dijalankan; kredensial input hanya berada
  di memori proses dan dibersihkan saat keluar. Tidak ada cookie yang dibuat,
  disimpan, atau dicetak oleh retry ini.
- **Body lengkap dan field runtime Langkah 7:** **belum tersedia**, karena
  tidak ada request Langkah 7. Tidak dibuat file respons kosong/sintetis dan
  tidak dipakai respons percobaan sebelumnya sebagai respons retry. Gate
  baru sudah disepakati, tetapi belum diuji runtime pada percobaan ini.
- **Observasi 70 detik:** tidak dijalankan karena baseline gagal lebih dahulu.
- **State rollback yang diminta sudah berlaku:** `docker_enabled=false`,
  RAST active/running PID **2334003**, `/healthz=ok`; worker inactive/MainPID
  **0**, UnitFileState **disabled**, Docker tetap active PID **2385**. Tidak
  dilakukan restart RAST tambahan yang tidak perlu karena aktivasi belum
  pernah dimulai. Tidak ada usaha membuat ulang container/image yang hilang
  atau mengembalikan perubahan pihak lain.

Ketujuh container running (`alist`, `cloudflared`, `dockhand`, `earnapp`,
`honeygain-1`, `honeygain-pot`, `webdav`) identik dengan baseline lama dalam
ID/status/PID/StartedAt/RestartCount/policy/ports/mounts. Verifikasi akhir
juga menunjukkan tidak ada perubahan layanan lain, container, mountinfo,
image, konfigurasi, atau nama AppData **dibanding snapshot baru 04:24**. Hasil
ini tidak menyembunyikan perbedaan dua objek/image terhadap baseline 03:55.

Hanya harness/evidence dan dokumentasi yang ditulis. Tidak ada perubahan
konfigurasi/akun/grup/unit, lifecycle workload, container exec, build image,
prune, mount, `/DATA`, atau layanan lain. Storage helper tetap tidak diaktifkan;
rencana setup sebelumnya tetap menunggu persetujuan tersendiri.

### Bukti tersimpan dan prasyarat percobaan berikutnya

Direktori bukti privat root-only:
`/var/backups/rast-docker-retry-20261205T042454+0700/`. Berisi baseline baru,
`comparison-with-0355.json`, `baseline-differences.json`, `result.json`,
`after-rollback.json`, `post-rollback-checks.json`, dan
`historical-docker-events.json`; tidak berisi kredensial, cookie, atau body login.
SHA-256:

- `baseline.json`: `b7581a5326dc29f7e2d738860f1526ad8fb9fdc335a2aec86daffafbd6d4d5fc`.
- `result.json`: `7d502b5f1b9ad29c665d39ac06450a9a8f7640faac36958d9088192d0ee9c816`.
- `historical-docker-events.json`: `9c79d360f9c24d41d3f43777f2969d66cf0883a8f682b44c1d25e5cbaa3f3167`.

**Jangan retry lagi tanpa rekonsiliasi/persetujuan baseline** yang secara
eksplisit mengakui penghapusan kedua container stopped/image tersebut dan
keadaan 10 container/7 running saat ini. Setelah itu, baru dapat diotorisasi
percobaan baru dengan gate reason sukses yang sama, capture body/field
nonrahasia sebelum evaluasi gate, serta observasi 70 detik. Tidak ada perubahan
produk atau pengenduran guardrail yang diajukan untuk meloloskan baseline ini.

## Retry baseline 10 container dihentikan karena restart CasaOS — 5 Desember 2026

**Status akhir: PREFLIGHT FAILED; worker belum dinyalakan.** Pada **04:57 WIB**,
pengguna mengonfirmasi bahwa penghapusan container `9router-go` dan `obsidian`
beserta image pada 04:19 adalah tindakan pengguna sendiri, serta menyetujui
baseline **10 container / 7 running**. Dengan konfirmasi ini, selisih objek
tersebut **bukan lagi anomali atau blocker yang belum disetujui**. Atribusi ini
berasal dari konfirmasi pengguna, bukan inferensi dari Docker events.

Gate Langkah 7 tetap persis: `dockerAvailable=true` **dan**
`dockerReason="docker worker is reachable"`. Nilai lain tetap gagal dan
mengharuskan rollback. Kewajiban menyimpan body lengkap/field nonrahasia
sebelum evaluasi serta observasi 70 detik tidak dilonggarkan.

### Preflight instalasi dan baseline yang dipakai

Pemeriksaan host **04:58:31 WIB** mengonfirmasi `rast-worker` UID **994**,
primary group `rast` GID **986**, supplementary group `docker`, unit dan
drop-in peer UID **996** masih ada dengan checksum yang sama. User web `rast`
tetap UID 996/grup `rast`, tanpa grup Docker. Worker masih inactive dan server
RAST masih PID **2334003**. Tidak ada komponen yang dibuat ulang.

Harness retry yang sudah diperiksa digunakan kembali dengan substitusi
terbatas: referensi snapshot 03:55 diganti snapshot pascapenghapusan
**04:24:54**, checksum bukti aktual diverifikasi, dan jumlah container yang
disyaratkan menjadi **10** sesuai persetujuan. Identitas/socket/hash biner,
peer positif/negatif, flag/env, listener/health, journal, resource headroom,
non-interferensi, gate API, serta observasi tetap sama.
Wrapper tanpa kredensial: `/tmp/rast-docker-retry-approved10-20261205.py`.

Eksekusi pada **05:02:22 WIB** berhenti pada pembandingan baseline sebelum
memulai worker. Hasilnya:

| Kriteria terhadap snapshot 04:24 yang disetujui | Hasil |
|---|---|
| Sepuluh container beserta ID/status/PID/StartedAt/RestartCount/policy/ports/mounts | **Cocok seluruhnya**, termasuk ketujuh container running. |
| Inventaris image | **Cocok**, tanpa image tambahan atau hilang. |
| Mountinfo, hash konfigurasi RAST/CasaOS/Samba/fstab, nama top-level AppData | **Cocok**. |
| RAST terhadap state pascarollback yang direkam | **Cocok**, PID 2334003, active/running, NRestarts 0. |
| Layanan selain RAST | **Tidak cocok hanya pada `casaos.service`**: ada restart yang belum tercakup persetujuan baseline. |

Error persis:

```text
New baseline differs from user-approved 04:24 post-removal baseline
```

### Restart CasaOS yang ditemukan, bukan aksi aktivasi retry

| Properti `casaos.service` | Snapshot 04:24 | Snapshot baru 05:02 |
|---|---|---|
| MainPID | 2303112 | **2367609** |
| NRestarts | 21 | **22** |
| ExecMainStartTimestamp | 03:02:00 WIB | **04:47:55 WIB** |
| ActiveState / SubState | active / running | active / running |

Pemeriksaan journal hanya-baca pada jendela 04:47:40–04:48:05, dengan
persistensi terbatas pada pesan **systemd PID 1**, mengonfirmasi:

- **04:47:55.059941:** `casaos.service: Main process exited, code=exited, status=2/INVALIDARGUMENT`
- **04:47:55.060235:** `casaos.service: Failed with result 'exit-code'.`
- **04:47:55.393603:** `casaos.service: Scheduled restart job, restart counter is at 22.`
- **04:47:55.917604:** `Started casaos.service - CasaOS Main Service.`

Ini membuktikan systemd sudah me-restart CasaOS **sebelum** instruksi retry
04:57 dan eksekusi harness 05:02, bukan restart yang dijalankan sebagai bagian
aktivasi ini. Label exit status `INVALIDARGUMENT` bukan diagnosis akar sebab
aplikasi; penyebab proses keluar belum ditetapkan. Tidak ada upaya mengubah,
memperbaiki, atau me-restart CasaOS. Persetujuan atas dua penghapusan container
tidak dianggap sebagai persetujuan atas restart layanan lain yang berbeda.

### State akhir, gate tertunda, dan non-interferensi

- **Belum ada aktivasi:** start worker, handshake, perubahan flag, dan restart
  RAST tidak dijalankan setelah baseline gagal. Akun/unit/drop-in digunakan
  sebagai target verifikasi saja, tanpa penulisan ulang atau daemon-reload.
- **Login/GET Langkah 7 belum dijalankan.** Input kredensial hanya berada di
  memori dan dibersihkan saat proses keluar; tidak ada cookie yang dibuat
  oleh retry ini. Karena tidak ada request Langkah 7, **tidak ada body atau
  nilai field runtime untuk disimpan**. Tidak dibuat respons kosong/sintetis
  dan tidak dipakai respons percobaan lama sebagai bukti baru.
- **Observasi 70 detik belum dijalankan**, karena gate baseline lebih dahulu
  gagal. Ini bukan klaim kelulusan atau soak test integrasi.
- **State rollback sudah berlaku tanpa perubahan pemulihan:**
  `docker_enabled=false`, RAST active/running PID **2334003**, `/healthz=ok`;
  worker inactive/MainPID **0**, disabled. Tidak dilakukan restart tambahan
  yang tidak perlu karena aktivasi belum dimulai. Docker tetap active PID
  **2385**; CasaOS sudah active kembali dengan PID 2367609 sebelum retry.
- Verifikasi akhir terhadap snapshot baru 05:02: seluruh layanan, sepuluh
  container, mountinfo, image inventory, hash konfigurasi, dan nama AppData
  **tidak berubah** selama pemeriksaan ini. Ketujuh workload `alist`,
  `cloudflared`, `dockhand`, `earnapp`, `honeygain-1`, `honeygain-pot`, `webdav`
  mempertahankan StartedAt/RestartCount dan metadata lain.
- Tidak ada prune, container lifecycle/exec, build/remove image, mutasi `/DATA`,
  mount, atau layanan lain. Storage helper tetap tidak dipasang/dijalankan.
  Hanya harness/evidence dan dokumentasi yang ditulis.

### Bukti dan tindak lanjut yang belum diotorisasi

Direktori bukti root-only:
`/var/backups/rast-docker-retry-20261205T050222+0700/`, berisi baseline,
`comparison-with-approved-0424.json`, `baseline-differences.json`,
`result.json`, `after-rollback.json`, `post-rollback-checks.json`,
`casaos-systemd-restart-evidence.json`, dan `final-preservation-checks.json`.
Tidak ada kredensial, cookie, body login, atau body API Langkah 7 di dalamnya.
SHA-256:

- `baseline.json`: `56cdd4d56dd44b8f9c3f7aab2d59a93db3e245c1fcc0aa3f103d6098052b2493`.
- `result.json`: `749001403a7693a5eb677e7065cd0ab23b0e5085895d779f66d1dd35cfa7d5c3`.
- `casaos-systemd-restart-evidence.json`: `04fbc35d0a54fe771e68215270ba7286cb0b8b2a176c10e657a8239303d210c6`.

Tiga checksum bukti retry 04:24 pada bagian sebelumnya juga dikoreksi ke
hasil pengukuran langsung; angka sebelumnya salah disalin ke dokumentasi.
Berkas bukti lama tidak ditimpa.

**Blocker berikutnya adalah rekonsiliasi restart CasaOS 04:47, bukan lagi
persetujuan penghapusan dua container.** Tidak ada retry otomatis, penerimaan
diam-diam terhadap perubahan layanan, atau perubahan kode untuk meloloskan
gate. Dibutuhkan keputusan atas restart tersebut dan baseline layanan yang
disetujui (atau investigasi kestabilan CasaOS) sebelum percobaan baru.

## Diagnosis restart CasaOS: ketidakstabilan heap berulang — 5 Desember 2026

**Putusan operasional: Tahan retry aktivasi Docker.** Berdasarkan hasil
investigasi mendalam berbasis bukti *read-only*, crash `casaos.service` pada
**04:47:55 WIB** **bukan kejadian tunggal (one-off)** dan bukan dipicu oleh
aktivitas RAST. Di host ini terbukti terdapat pola ketidakstabilan *runtime heap
Go* yang kronis dan berulang pada biner CasaOS yang terpasang.

Memberikan lampu hijau untuk *retry* aktivasi Docker atas asumsi bahwa CasaOS
stabil tidak dapat dibenarkan secara teknis. Sekalipun jendela observasi pasca-gate
70 detik nantinya dapat dilewati, hal tersebut tidak membuktikan bahwa CasaOS telah
stabil, karena crash heap dapat terjadi sewaktu-waktu di luar jendela observasi
singkat.

Status host tetap dipertahankan pada kondisi aman, nonaktif, dan tanpa mutasi:
- `docker_enabled = false` di `/etc/rast/rast.toml`;
- `rast.service` aktif dan sehat (`/healthz` 200 OK, listener `192.168.100.40:8720`, PID **2334003**);
- `rast-worker.service` dalam kondisi stopped/inactive (PID 0) dan disabled;
- Tidak ada modifikasi host, tidak ada perubahan konfigurasi, tidak ada restart layanan, dan tidak ada instalasi/penghapusan paket baru.

### 1. Kronologi dan bukti crash 04:47:55 WIB

Pemeriksaan log native `/var/log/casaos/log.log` dan journal systemd pada rentang
waktu kejadian mengonfirmasi urutan fakta berikut (5 Desember 2026, WIB):

| Waktu (WIB) | Bukti kejadian |
|---|---|
| 04:43:05.068 | Baris terakhir log native `/var/log/casaos/log.log` sebelum crash: deteksi CPU thermal zone `x86_pkg_temp` (level `info`). |
| 04:47:54.037 | Request HTTP terakhir yang tercatat selesai: `POST /v1/notify/system_status`, HTTP **200**, tanpa pesan error. |
| 04:47:55.043 | Journal proses CasaOS mencatat fatal error runtime Go: **`fatal error: found pointer to free object`**. |
| 04:47:55.059 | systemd PID 1 mencatat proses lama (PID **2303112**) keluar: **`status=2/INVALIDARGUMENT`**, result `'exit-code'`. |
| 04:47:55.393 | systemd menjadwalkan restart otomatis; restart counter naik menjadi **22**. |
| 04:47:55.917 | Proses baru (PID **2367609**) aktif kembali melayani request. |

Stack trace fatal runtime Go pada journal proses CasaOS mencakup:
```text
runtime.throw
runtime.(*mspan).reportZombies
runtime.(*sweepLocked).sweep
runtime.(*mcentral).uncacheSpan
```

**Temuan teknis penting:**
1. Crash fatal terjadi di dalam fase pembersihan (*sweep*) Garbage Collector Go saat
   GC mendeteksi adanya pointer yang mengarah ke objek heap yang sudah dibebaskan
   (*found pointer to free object*).
2. Status systemd `INVALIDARGUMENT` adalah pemetaan bawaan systemd untuk proses yang
   keluar dengan exit code 2 (standar unhandled fatal throw/panic pada Go runtime),
   **bukan** bukti bahwa argumen baris perintah CLI salah atau sintaks berkas
   konfigurasi tidak valid.
3. Baris stderr terakhir dari proses lama sebelum exit adalah frame
   `os/exec/exec.go:732` (bagian dari dump goroutine traceback Go), bukan pesan
   kegagalan eksekusi child process eksternal.

### 2. Riwayat restart: 44 crash fatal berkode 2 lintas boot

Pemeriksaan log journal persisten systemd yang mencakup 3 sesi boot sejak
**30 November 2026** membuktikan bahwa crash ini merupakan kegagalan berulang:

- Ditemukan total **44 kali exit berkode 2** pada `casaos.service`.
- **43 dari 44 exit** secara eksplisit memuat pesan fatal corruption heap Go:
  - **34 kali:** `fatal error: found pointer to free object`
  - **9 kali:** `fatal error: found bad pointer in Go heap (incorrect use of unsafe or cgo?)`
- Pada boot yang sedang berjalan saat ini (dimulai **2 Desember 2026 09:45:31 WIB**),
  telah terjadi **22 kali crash**, konsisten dengan nilai counter `NRestarts=22`.
- Interval antarkejadian crash dalam boot yang sama sangat bervariasi:
  - Minimum: sekitar **3 menit 35 detik**;
  - Median: **112,92 menit** (~1,88 jam);
  - Maksimum: **7 jam 55 menit**.

Daftar lengkap timestamp exit code 2 yang tercatat (WIB):
- **30 November 2026 (8 kali):** 09:31:48, 10:37:28, 11:46:43, 13:09:33, 13:36:53, 13:59:18, 19:28:18, 22:35:23.
- **1 Desember 2026 (10 kali):** 02:03:13, 02:06:48, 02:29:38, 04:00:53, 10:29:09, 13:31:14, 14:53:49, 15:01:54, 16:23:54, 22:02:49.
- **2 Desember 2026 (8 kali):** 00:05:39, 02:01:24, 03:38:19, 05:56:49, 14:17:06, 16:58:00, 20:24:05, 20:56:55.
- **3 Desember 2026 (12 kali):** 00:35:25, 01:30:20, 02:30:45, 02:52:35, 04:28:50, 04:37:35, 05:52:15, 09:26:15, 11:26:15, 12:18:50, 18:10:30, 23:34:35.
- **4 Desember 2026 (4 kali):** 01:27:50, 09:22:50, 13:26:50, 19:46:30.
- **5 Desember 2026 (2 kali):** 03:02:00, 04:47:55.

Data ini adalah batas riwayat journal yang tersimpan di host, bukan klaim bahwa
masalah pertama kali bermula pada 30 November. Namun, riwayat ini membuktikan
secara konklusif bahwa restart 04:47:55 WIB adalah manifestasi kronis dari
ketidakstabilan yang sudah ada sebelumnya.

### 3. Analisis korelasi dengan penghapusan aplikasi pengguna

Pengguna menghapus container `9router-go` dan `obsidian` beserta image-nya pada
pukul **04:19 WIB** (28 menit sebelum crash 04:47:55 WIB). Dilakukan evaluasi
korelasi:

1. **Bukan akar penyebab:** Pola 44 crash dengan tanda fatal heap yang sama sudah
   terjadi berulang kali sebelum 5 Desember 2026, jauh sebelum kedua aplikasi
   tersebut dihapus pengguna dan sebelum fork RAST di-deploy.
2. **Ketiadaan jejak operasi penghapusan pada log CasaOS:** Pencarian pada log native
   `/var/log/casaos/log.log` pada jendela 04:15–04:50 WIB tidak menemukan entri nama
   `9router-go`, `obsidian`, maupun kata kunci operasi `delete`, `remove`,
   `uninstall`, atau `reconcile`. Log `casaos-app-management` pada jendela tersebut
   didominasi oleh pesan berkala `extension x-casaos not found in docker-compose`.
3. **Batas penilaian:** Tidak adanya entri log bukan bukti mutlak tidak adanya
   operasi latar belakang. Pada memory corruption Go heap, korupsi pointer dapat
   terjadi pada operasi baca/tulis sebelumnya dan baru memicu fatal panic saat GC
   sweep berikutnya menyentuh span terkait. Meski demikian, tidak ada bukti bahwa
   tindakan penghapusan container pada 04:19 menjadi pemicu unik crash 04:47:55.

### 4. Analisis biner dan kandidat akar masalah upstream

Identitas biner CasaOS yang terpasang di host:
- Lokasi berkas: `/usr/bin/casaos` (ukuran **6.846.944 byte**).
- Commit build: `ba285cb8bddb85fbd93060b3a8b944f35dd7a7ad`.
- Tanggal build: **19 Desember 2024, 03:16:35 UTC**.
- Toolchain runtime: **Go 1.23.4** (teridentifikasi pada jalur file runtime Go dalam stack trace).
- Waktu modifikasi berkas biner, unit systemd, dan berkas konfigurasi bertanggal
  **16 Juni 2026**; tidak ada pembaruan paket atau manipulasi biner mendadak
  di sekitar waktu crash.

**Korelasi bug upstream (`IceWhaleTech/CasaOS#2581` & PR `#2582`):**
- Di repositori upstream CasaOS, tercatat issue resmi (#2581) dan PR perbaikan
  (#2582) dengan gejala identik: crash fatal `found pointer to free object` dan
  `found bad pointer in Go heap (incorrect use of unsafe or cgo?)` saat GC sweep.
- Akar masalah pada PR upstream tersebut terlacak pada pemaksaan konversi pointer
  tidak aman (`unsafe.Pointer`) saat mengonversi struktur statistik I/O jaringan
  antara pustaka pihak ketiga `gopsutil` dan model internal CasaOS:
  `item := *(*model.IOCountersStat)(unsafe.Pointer(&n))`. Ketidaksesuaian ukuran
  atau tata letak field (*struct alignment/layout mismatch*) menyebabkan pembacaan
  memori melampaui batas (*out-of-bounds heap reading*), mencemari metadata heap
  Go, dan meledak saat GC sweep dijalankan.
- **Status evaluasi:** Ini merupakan kandidat hipotesis teknis paling relevan dan
  konsisten dengan stack trace serta biner Go 1.23.4 di host. Namun, ini dicatat
  sebagai kandidat penyebab upstream, bukan klaim perbaikan lokal yang sudah
  terverifikasi pada lingkungan host ini.

### 5. Batas pengerjaan dan disiplin operasional

- **Investigasi murni read-only:** Pemeriksaan dijalankan tanpa mengubah konfigurasi
  host, tanpa me-restart layanan, dan tanpa menginstal/menghapus berkas apa pun.
- **Penanganan kegagalan tool lingkungan:** Pemanggilan tool lingkungan eksternal
  sempat menemui pesan `run_officejs is not available here` pada sesi sebelumnya.
  Seluruh pemeriksaan lanjutan diselesaikan secara langsung dan aman menggunakan
  pemeriksaan log dan journal secara terisolasi.
- **Tidak ada modifikasi tidak terotorisasi:** Tidak dilakukan penambalan biner mandiri,
  penggantian file executable, atau kompilasi ulang kode CasaOS.
- **Rekomendasi operasional saat investigasi selesai:** Retry aktivasi Docker RAST
  ditahan, menunggu keputusan terpisah pengguna. Keputusan berikutnya untuk retry
  meski ada riwayat crash dan hasil pelaksanaannya dicatat di bawah; riwayat crash
  dan hipotesis upstream di atas tidak dibatalkan oleh hasil retry yang singkat.

## Retry Docker #3 atas izin pengguna — 5 Desember 2026

**Hasil: Langkah 1–7 PASS; Docker RAST aktif, worker running tetapi tetap disabled
untuk boot. Tidak ada rollback karena tidak terjadi kegagalan gate/gangguan.**
Pengguna secara eksplisit mengizinkan retry memakai baseline **10 container / 7
running**, meski CasaOS punya riwayat crash. Crash CasaOS sendiri harus dicatat
terpisah dan bukan otomatis kegagalan Docker, kecuali mengganggu langkah retry.
Izin ini tidak mencakup patch/restart CasaOS, storage helper, enable worker saat
boot, atau operasi lifecycle/prune container. Seluruh waktu tabel dalam WIB.

### Pelaksanaan Langkah 1–7

Checkout sumber `d60df0d`; SHA-256 biner tetap
`f6564494a86f72c8db42b77bef9349a276a9e0d7a85ccb9e3c46d6db369a689d`.
Harness `/tmp/rast-docker-retry3-20261205.py` memakai pemeriksaan snapshot dari
harness percobaan pertama, tanpa menjalankan ulang instalasi akun/unit.
Kredensial diberikan lewat stdin, dipakai sekali pada login Langkah 7, lalu
mapping kredensial serta cookie jar dibersihkan. Tidak ada kredensial/cookie yang
ditulis ke file, bukti, atau git. Core dump proses dinonaktifkan.

| Langkah | Waktu | Hasil terverifikasi |
|---|---|---|
| 1. Baseline | 06:10:10.710 | 10 container, tepat 7 running sesuai baseline yang disetujui. `casaos.service` PID **2367609**, `NRestarts=22`, mulai terakhir **04:47:55 WIB**; `rast.service` PID **2334003**, `NRestarts=0`. Worker inactive/disabled; `docker_enabled=false`. MemAvailable 2845 MiB. |
| 2. Akun existing | 06:10:10.828 | `rast-worker` UID **994**, GID **986**, shell nologin, grup Docker GID 987. UID server `rast` **996** tidak mendapat grup Docker. Tidak membuat/mengubah akun. |
| 3. Unit existing | 06:10:11.487 | Unit loaded, tidak perlu daemon-reload, hash sama dengan `deploy/rast-worker.service`; drop-in `20-peer-uid.conf` tepat `RAST_WORKER_ALLOWED_UID=996`. Tidak memasang/mengubah unit/drop-in. |
| 4. Start terisolasi | 06:10:12.058 | Worker PID **2420789**, `NRestarts=0`, socket `/run/rast/worker.sock` mode **0660**, owner `rast-worker:rast`; server masih disabled. Tidak ada warning/error startup worker. |
| 5. Handshake | 06:10:12.251 | Sebagai UID `rast`, `op=version` → `ok=true`, `protocolVersion=1`, `rastVersion="0.11.0"`, Docker `29.10.1`. Sebagai UID `nobody` **65534** dengan grup `rast` (agar bisa menembus izin filesystem socket), koneksi ditutup/reset tanpa respons sukses: penolakan peer UID terverifikasi. |
| 6. Aktivasi server | 06:10:12.746 | Hanya boolean `/etc/rast/rast.toml` berubah `false` → `true`; restart **hanya `rast.service`**. PID baru **2420891**, `NRestarts=0`, `/healthz=ok`, hash executable tetap. Tidak ada warning/error restart server. |
| 7. API + observasi | 06:10:12.817–06:11:23.494 | Login HTTP 200; laporan awal dan akhir HTTP 200. Keduanya **`dockerAvailable=true` DAN `dockerReason="docker worker is reachable"`**. Observasi **70.565 detik** setelah gate awal, dengan pemeriksaan invariants tiap 10 detik dan sampling CasaOS sekitar tiap 1 detik. Semua pemeriksaan PASS. |

SHA-256 konfigurasi sebelum:
`01b650dcbb52b2a9ddd47ee9f36c36d6058d21c1342ca54e37b19369d588f528`;
sesudah:
`3c90b61120eaa3687e1fdc7fc171453f6aab689617688bd6663b35313deef9d5`.
Perbandingan byte memastikan tidak ada perubahan selain boolean Docker.
Gate lama `dockerReason=null` dan ekspektasi field `containerCount` yang tidak ada
di schema laporan sudah dikoreksi pada tabel prosedur; bukan dipakai sebagai gate.

### Jawaban: apakah CasaOS masih crash selama/setelah retry ini?

**Tidak ada crash/restart CasaOS yang teramati dalam jendela retry dan observasi
70 detik ini. Ini BUKAN bukti bahwa bug heap CasaOS sudah diperbaiki.**

- Sebelum retry **06:10:10**: MainPID **2367609**, `NRestarts=22`, active/running.
- Sesudah observasi **06:11:23**: MainPID **2367609**, `NRestarts=22`, active/running;
  `ExecMainCode=0`, `ExecMainStatus=0`. Ada **72 sampel CasaOS** selama pelaksanaan.
- Journal `casaos.service` sejak awal harness sampai akhir tidak memuat baris baru
  yang cocok dengan fatal heap (`found pointer to free object`, `bad pointer in
  Go heap`, `fatal error:`), `Main process exited`, failed result, atau restart
  terjadwal. Daftar `selectedJournalLines=[]` disimpan pada bukti. Tidak ada
  timestamp/exit code crash baru untuk dilaporkan dan tidak ada langkah retry
  yang terganggu oleh crash CasaOS.
- Pemeriksaan status tambahan **06:12:12 WIB**, lalu **06:15:59 WIB**, juga
  menunjukkan PID **2367609** dan `NRestarts=22` tetap. Pada pemeriksaan terakhir,
  10 snapshot container masih identik; **152 entri journal** sejak awal retry
  ditinjau dan **0** cocok dengan penanda crash/restart. Ini pemeriksaan titik
  waktu dan journal, bukan klaim sampling kontinu setelah **06:11:23**.
- Crash terakhir yang tercatat tetap **04:47:55 WIB** dari investigasi sebelumnya.
  Tidak ada patch/update CasaOS atau verifikasi tambahan upstream #2581/#2582.

### Non-interferensi dan batas hasil

Perbandingan seluruh **10 container** sebelum/sesudah mencakup ID, nama, status,
PID, StartedAt, RestartCount, restart policy, mounts, ports, dan label project/shell.
Seluruhnya identik; tiga container stopped tetap stopped. Untuk tujuh yang running,
**uptime tidak di-reset** (StartedAt identik; waktu berjalan bertambah normal):

| Container | PID sebelum = sesudah | StartedAt sebelum = sesudah (UTC) | RestartCount sebelum = sesudah |
|---|---:|---|---:|
| alist | 3049 | `2026-12-02T02:45:46.421024991Z` | 0 |
| cloudflared | 3054 | `2026-12-02T02:45:46.463044143Z` | 0 |
| dockhand | 3048 | `2026-12-02T02:45:46.468810643Z` | 0 |
| earnapp | 3077 | `2026-12-02T02:45:46.413618256Z` | 0 |
| honeygain-1 | 6370 | `2026-12-02T02:47:43.782349931Z` | 10 |
| honeygain-pot | 1757872 | `2026-12-04T00:59:59.893543744Z` | 2 |
| webdav | 3055 | `2026-12-02T02:45:46.457114725Z` | 0 |

- PID/start timestamp/restart count layanan lain yang dimonitor (terminal, Docker,
  komponen CasaOS, SMB) tidak berubah. Tidak ada restart Docker/CasaOS.
- Mountinfo, konfigurasi CasaOS/SMB/fstab, daftar top-level AppData, dan inventaris
  image/tag/ID tetap identik; tidak ada global prune, lifecycle/exec container,
  import/adoption, handover, atau modifikasi AppData oleh langkah retry.
- **72 sampel resource**: MemAvailable minimum **2831 MiB**, memory full PSI
  avg10 maksimum **0.0**, load1 maksimum sekitar **0.5903**. Tidak ada kegagalan
  resource guard; server tidak mengeluarkan warning/error selama observasi.
- Laporan tetap **20 AppData / 72 mounts**; sembilan native mapping masih terblokir
  karena storage helper belum terpasang. Tidak berubah menjadi klaim mapping PASS.
  `portConflicts=[]` tidak membuktikan bebas konflik ketika mapping belum lengkap.
- Worker tetap **disabled** pada boot, tetapi **active/running** saat ini.
  Ketahanan integrasi setelah reboot belum diuji atau diotorisasi dalam tugas ini.
- Risiko shared daemon dan prewarm/reaper sandbox yang dibahas di atas tetap ada;
  hasil ini bukan izin menggunakan operasi Docker generik pada container CasaOS.
- Satu ekstraksi ringkasan bukti setelah harness selesai gagal `KeyError` karena
  memakai alias `startedAt` alih-alih field snapshot `started`. Pembacaan ulang
  dengan field asli berhasil; ini kesalahan pelaporan read-only, bukan kegagalan
  langkah aktivasi/gate dan tidak mengubah hasil PASS atau memicu mutasi host.
  Validasi mode bukti berikutnya menemukan `final-check.json` tambahan bermode
  0644 di dalam direktori root-only 0700; mode diperketat menjadi 0600, lalu
  pemeriksaan izin seluruh bukti dan pemeriksaan konsistensi diulang PASS.

### Bukti lengkap Langkah 7 (tanpa cookie/kredensial)

Direktori lokal **root-only** (mode 0700; berkas mode 0600):
`/var/backups/rast-docker-retry3-20261205T061010+0700/`.
Raw body disimpan **lengkap**, bukan hanya ringkasan. Untuk setiap respons, file
`*-fields.json` memetakan **465 nilai leaf/empty field** dengan JSON path; setiap
struktur/array lengkap tersedia dalam raw body. Bukti host tidak ditambahkan ke git.

| Bukti | Isi / SHA-256 |
|---|---|
| `step7-initial-body.json` | 11924 byte; `72ca5e138c3b1de81a499e8d7841ea2eb1e314558edddc854e9e10b102355d5c` |
| `step7-final-body.json` | 11924 byte; `b3c228bffbc16be656a7f4e7d7484c18c9b2f0511a63e076d9398b22215c0ae6` |
| `step7-initial-fields.json`, `step7-final-fields.json` | Nilai setiap field bertingkat; tidak menyimpan header HTTP, cookie, atau payload login. |
| `baseline.json`, `after.json` | Snapshot lengkap container/service/config hash/mountinfo/AppData/image. |
| `casaos-observation.json` | Sebelum/sesudah CasaOS, 72 sampel, rentang waktu journal, dan daftar baris crash/restart baru (kosong). |
| `resource-samples.json`, `result.json` | Resource, timestamp setiap langkah, invariants, serta hasil akhir `PASS_DOCKER_ENABLED_WORKER_RUNNING_NOT_BOOT_ENABLED`. |
| `final-check.json` | Status titik waktu tambahan 06:12:12 WIB. |
| `post-documentation-check.json` | Status CasaOS dan snapshot container tetap pada 06:15:59 WIB; 152 entri journal ditinjau, 0 penanda crash/restart baru. |

Field top-level respons awal/akhir (nilainya sama kecuali waktu pembuatan):

| Field | Nilai terverifikasi |
|---|---|
| `detected` | `true` |
| `markers` | Array 2 marker; nilai lengkap di raw body dan field map. |
| `appdataPath` / `appdataReadable` / `appdataError` | `"/DATA/AppData"` / `true` / `null` |
| `apps` | 20 item; 9 `mappingError` native; nilai per item di bukti lengkap. |
| `mounts` | 72 item; nilai per item di bukti lengkap. |
| `dataIsMount` | `false` |
| `dockerAvailable` / `dockerReason` | `true` / `"docker worker is reachable"` |
| `portConflicts` / `imports` / `adoptedMounts` | `[]` / `[]` / `[]` |
| `generatedAtMs` | Awal `1796425812815`; akhir `1796425883062`. |

Body awal/akhir identik setelah hanya `generatedAtMs` dikecualikan. Sesi login
hanya berada di RAM dan dibersihkan setelah pemeriksaan; tidak ada kredensial
atau cookie di dokumentasi maupun bukti yang disimpan.


