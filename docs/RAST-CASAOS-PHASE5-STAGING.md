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

## Persiapan validasi host live (read-only) — 4 Desember 2026

**Inventaris dan backup file-level telah selesai diverifikasi.** Ini hanya
menutup persiapan host, bukan validasi API live, uji adopsi/import/handover,
restore aplikasi, atau izin cutover. Berbeda dari bagian pengujian VM di atas,
target sesi ini adalah host aktif. [Baseline 3 Desember](RAST-CASAOS-PHASE5-LIVE-BASELINE.md)
tetap menjadi catatan historis; keterbatasan izin baca dan ketiadaan backup
pada baseline tersebut telah ditangani dalam sesi ini.

### Waktu, kandidat, dan batas operasi

- Inventaris: **4 Desember 2026, 23:00:02–23:00:04 WIB**.
  Pembuatan arsip: **23:02:48–23:03:46 WIB**.
  Verifikasi arsip/ekstraksi: **23:05:15–23:06:50 WIB**;
  pemeriksaan metadata dan extended attributes selesai **23:09:07 WIB**.
- Branch tetap `fix/casaos-native-adoption`, dengan HEAD awal
  `d9e7ab3ec62699b53841e1e65d058977d2e1c91f`.
  `git ls-remote` mengonfirmasi tip `origin/dev-rastplus`
  `4905e5555a39ae7ca854a8839597e4c222dab9ca` dan tip remote branch kerja yang
  sama dengan HEAD awal. Tidak ada checkout, merge, deploy, atau build baru.
- `sudo -n` tersedia untuk pembacaan lengkap data milik root dan penulisan
  backup terpisah. Tidak ada perubahan izin sumber, layanan, mount, restart
  policy, atau lifecycle container; VM staging tidak dinyalakan.
- Tidak ada panggilan API adopsi/import/handover maupun audit API live RAST
  dalam sesi ini. Tidak ada stop/restart/reload CasaOS, Docker, RAST, atau Samba.

### Snapshot host

| Komponen | Hasil |
|---|---|
| CasaOS | `casaos -v`: `v0.4.15` |
| Docker | Client dan server `29.10.1`; Compose `v5.8.1` |
| Docker endpoint | Lokal: `unix:///var/run/docker.sock` |
| `/DATA` | Direktori pada `/dev/sda2`, mount `/`, ext4 `rw,relatime`; bukan mount tersendiri |
| Disk sekunder | `/dev/sdb1` pada `/mnt/hdd2_HDD-1`, ext4 `rw,noatime`; tidak diadopsi |
| Isi langsung `/DATA` | `AppData`, `Documents`, `Downloads`, `Gallery`, `Media` |
| AppData | 20 direktori langsung, 16.513 file reguler, 1.538.239.705 byte logis; tidak ada permission error |
| Compose | 20 file Compose pada 19 direktori native CasaOS; 4 Compose tambahan di notebook AppData; seluruh referensi Compose pada label container ditemukan |
| Container | 12 terdaftar: 7 `running`, 5 `exited`; tidak ada container yang dinyalakan/dihentikan |
| Layanan | Enam unit CasaOS, Docker, RAST, `rast-terminal`, `smbd`, dan `nmbd` tetap `active/running` |

Direktori AppData yang diinventarisasi dan diarsipkan secara rekursif:
`9router-go`, `alist`, `anaconda3`, `bazarr`, `big-bear-dockhand`,
`big-bear-seerr`, `blinko`, `casaos-cloudflared`, `config`, `crawl4ai`,
`gopeed`, `jellyfin`, `multica`, `n8n`, `obsidian`, `prowlarr`, `pycharm`,
`qbittorrent`, `radarr`, dan `sonarr`.

| Container berjalan | Image | Compose project | Port host | Data/binding penting |
|---|---|---|---|---|
| `earnapp` | `ghcr.io/xterna/earnapp:latest` | Tidak ada label | Tidak ada | Docker volume → `/etc/earnapp` |
| `alist` | `xhofe/alist:latest` | `alist` | `5244/tcp` | `/` → `/host` read/write; AppData `alist/data` → `/opt/alist/data` |
| `webdav` | `ugeek/webdav:amd64` | `webdav` | `5005/tcp` | `/mnt/hdd2_HDD-1/WebDav` → `/media` |
| `cloudflared` | `wisdomsky/cloudflared-web:latest` | `cloudflared` | Tidak ada | AppData `casaos-cloudflared/config` → `/config`; Docker volume → `/root/.cloudflared` |
| `honeygain-pot` | `ghcr.io/xterna/honeygain-pot` | `honeygain` | Tidak ada | Tidak ada mount |
| `honeygain-1` | `honeygain/honeygain` | `honeygain` | Tidak ada | Tidak ada mount |
| `dockhand` | `fnsys/dockhand:latest` | `big-bear-dockhand` | `3003/tcp` | AppData `big-bear-dockhand/data` → `/app/data`; socket Docker |

Container yang tetap `exited`: `earnapp1`, `omniroute_old-omniroute_old-1`,
`9router-go`, `obsidian`, dan `hgi-manager`.
Inventaris privat mencatat ID, image, status/start time/restart count,
restart policy, port, mount, label project/path Compose, dan **nama variabel
Env saja**. Nilai environment runtime tidak disalin ke inventaris atau Git.

Metadata konfigurasi SMB menunjukkan enam share melalui
`/etc/samba/smb.casa.conf`, dengan `guest ok = Yes`, `read only = No`, dan
`force user = root`; path mencakup `/mnt` dan `/home/ubuntu`. Konfigurasi ini
tidak diubah. Tujuan backup `/var/backups` tidak berada di bawah path share
tersebut. Binding root read/write Alist dan socket Docker Dockhand tetap
menjadi batas keamanan host yang sudah ada, bukan diperbaiki oleh sesi ini.

### Isi dan lokasi backup privat

Direktori backup, hanya dapat diakses root (`0700`):

```text
/var/backups/rast-phase5-live-20261204T230300+0700/
```

Waktu pengambilan yang otoritatif adalah timestamp inventaris/hasil di atas,
bukan timestamp pada nama direktori. Arsip `appdata-compose.tar` berukuran
**1.567.692.800 byte**, dengan SHA-256:

```text
abdbbcf3d9132266485cba2e267c31d6cbfe26ab4f7bff0147e07562ed058178
```

Cakupan arsip:

- Seluruh pohon `/DATA/AppData`, termasuk file tersembunyi dan symlink tanpa
  mengikuti targetnya. Empat socket Unix runtime dikecualikan secara eksplisit:
  `obsidian/config/.XDG/.obsidian-cli.sock`,
  `obsidian/config/.XDG/wayland-1`,
  `pycharm/config/.XDG/wayland-0`, dan
  `pycharm/config/.XDG/wayland-1` (semuanya relatif terhadap AppData).
- Seluruh pohon `/var/lib/casaos/apps`: 34 file reguler, 460.829 byte logis,
  termasuk 20 Compose, salinan Compose `.bak`, konfigurasi pendamping, dan
  `.env` Honeygain. Empat Compose notebook di bawah AppData ikut terarsip,
  tetapi bukan bukti empat aplikasi CasaOS tambahan yang berjalan.
- Total **21.837 entri terarsip**: 16.547 file reguler, 5.286 direktori, dan
  4 symlink. UID/GID numerik, mode, sparse files, ACL, dan extended attributes
  diminta melalui GNU tar (`--format=pax --numeric-owner --sparse --acls
  --xattrs --xattrs-include=*`). Daftar sumber eksplisit memakai
  `--no-recursion --null --verbatim-files-from`; file/direktori dibaca dengan
  `O_NOATIME`/`--atime-preserve=system`.

Bukti pendamping di direktori yang sama: `inventory-before.json`,
`inventory-after.json`, `sources.nul`, `archive-result.json`,
`archive-manifest.json`, `verification.json`, `metadata-verification.json`,
log stdout/stderr tar, serta tiga skrip audit `inventory.py`, `backup.py`,
dan `verify.py`. `SHA256SUMS` memuat checksum arsip;
`EVIDENCE-SHA256SUMS` memuat checksum 16 file bukti termasuk arsip.
File bukti dan arsip ditutup dengan mode owner-read-only **`0400`** setelah
verifikasi. Nilai rahasia mungkin ada di arsip Compose/AppData, sehingga
arsip, inventaris mentah, hasil ekstraksi, dan skrip audit **tidak masuk Git**.

### Hasil verifikasi dan batas jaminan

- Pembuatan arsip dan ekstraksi terisolasi: **exit 0**, stderr kosong.
  Hasil ekstraksi dipertahankan di `verify-restore/` di bawah direktori backup,
  bukan pada `/DATA` atau `/var/lib/casaos/apps`.
- Keanggotaan arsip cocok dengan seluruh daftar sumber selain empat socket.
  **16.547/16.547 file** cocok SHA-256 antara arsip dan ekstraksi; file sumber
  juga cocok saat dibaca ulang. Tidak ada file baru/hilang, drift konten,
  atau error pembacaan pada pemeriksaan ulang.
- Tipe, UID/GID, dan mode semua entri hasil ekstraksi cocok dengan arsip;
  extended attributes sumber dan ekstraksi cocok pada **21.837/21.837 entri**.
  Perbandingan metadata sumber sebelum/sesudah tidak menemukan perubahan tipe,
  mode, UID/GID, ukuran, `mtime`, atau `ctime`.
- **Efek baca yang tercatat:** `atime` empat symlink berubah akibat `readlink`:
  `big-bear-seerr/config/logs/.machinelogs.json`,
  `big-bear-seerr/config/logs/seerr.log`,
  `obsidian/config/.XDG/selkies-cups/bin/daemon`, dan
  `obsidian/config/.XDG/selkies-cups/bin/filter` (relatif terhadap AppData).
  Timestamp akses tidak dipulihkan karena pemulihan akan menulis ke sumber.
  Dengan demikian, klaim read-only di sini berarti tidak ada operasi penulisan
  sumber, **bukan** jaminan bahwa seluruh metadata akses filesystem identik.
- State, PID, dan start time sebelas layanan tidak berubah. ID, state,
  start time, restart count, restart policy, port, dan mount container tetap
  sama. `/proc/self/mountinfo` serta hash dua konfigurasi CasaOS dan dua
  konfigurasi Samba yang ditemukan juga identik sebelum/sesudah.
- Backup adalah salinan **file-level online**, bukan snapshot atomik atau
  application-consistent. Lulus hash/ekstraksi tidak membuktikan recovery
  database/aplikasi. Backup berada pada filesystem root yang sama dengan
  `/DATA`, bukan salinan off-host atau perlindungan terhadap kerusakan disk.
- Tidak dicakup: Docker volume di `/var/lib/docker/volumes`, bind data di luar
  AppData seperti WebDav dan `/data/docker/volumes/omniroute-data/_data`,
  image/container writable layer, sisa isi `/DATA`, database/config RAST,
  serta target symlink absolut `/usr/lib/cups/daemon` dan `/usr/lib/cups/filter`.
  Enam share SMB hanya diinventarisasi, bukan seluruh datanya di-backup.

**Persetujuan yang diperlukan sebelum melangkah lebih jauh:** audit API live
memerlukan endpoint/build RAST yang benar dan akses admin yang disetujui;
jangan restart/deploy layanan untuk mendapatkannya dalam scope ini. Backup
application-consistent memerlukan prosedur backup online spesifik aplikasi
atau persetujuan window quiesce/stop yang menyebut container, durasi, dan
langkah rollback; restore aplikasi harus diuji di target terisolasi.
Adopsi/import/handover host, perubahan Samba/mount/restart policy, reboot,
cutover, dan penghapusan CasaOS memerlukan persetujuan perubahan tersendiri.
Tidak ada langkah tersebut yang dijalankan dalam sesi persiapan ini.

## Validasi live read-only: terblokir autentikasi — 5 Desember 2026

**BLOCKED: GET ke listener RAST live mengembalikan 401, bukan laporan CasaOS.**
Perbandingan report dengan mount `/DATA`, isi AppData, dan container berjalan
belum dapat dilakukan. Item validasi live read-only pada
[checklist Phase 5](RAST-CASAOS-REPLACEMENT-PLAN.md#phase-5--adopsi--migrasi-live-container-mount--share-dari-casaos)
tetap **belum dicentang**. Tidak ada validasi atau uji migrasi live yang
boleh disimpulkan lulus dari percobaan ini.

### Identitas target dan respons yang diamati

Pemeriksaan read-only dilakukan **5 Desember 2026 sekitar 00:27 WIB**, pada
branch `fix/casaos-native-adoption`, HEAD `591fbfe`. `systemctl show`
dan pemetaan socket TCP menggunakan `sudo -n ss -lntp` menunjukkan:

| Pemeriksaan | Hasil |
|---|---|
| Unit RAST | `rast.service`, `active/running`, PID `1256` |
| Executable/proses | `/usr/local/bin/rast serve`; `/proc/1256/exe` menunjuk ke `/usr/local/bin/rast` |
| Waktu mulai RAST | 2 Desember 2026, 09:45:37 WIB |
| Listener milik PID RAST | **`192.168.100.40:8720`**, bukan `127.0.0.1:7777` |
| Konfigurasi proses | `RAST_CONFIG=/etc/rast/rast.toml`; nilai rahasia environment tidak ditampilkan |
| Pemilik listener `*:7777` | Proses **`mihombreng`**, PID `1065`, bukan RAST |

Satu permintaan GET tanpa cookie atau header autentikasi dikirim langsung ke
listener RAST; proxy dilewati (`--noproxy '*'`), dengan timeout 10 detik,
tanpa mengikuti redirect atau melakukan login. `curl` selesai tanpa error
transport; alamat remote terkonfirmasi `192.168.100.40:8720`.

```text
GET http://192.168.100.40:8720/api/admin/storage/casaos
HTTP/1.1 401 Unauthorized
content-type: application/json
cache-control: no-store

{"error":{"code":"unauthorized","message":"authentication required"}}
```

Header HTTP `Date` adalah `Fri, 04 Dec 2026 17:27:59 GMT`, yaitu
**5 Desember 2026, 00:27:59 WIB**. Respons tidak memuat inventaris CasaOS.
Status 401 saja tidak membuktikan handler report tersedia pada build live;
keberadaan dan hasil handler tetap harus diperiksa dengan akses admin yang sah.

### Ketidakcocokan dan cakupan yang belum terverifikasi

- **Alamat audit historis tidak sesuai proses RAST.** Hasil 404 dari
  `127.0.0.1:7777` pada [baseline 3 Desember](RAST-CASAOS-PHASE5-LIVE-BASELINE.md)
  tidak dapat dipakai sebagai bukti bahwa route tidak tersedia pada RAST live.
  Pemetaan listener saat ini menunjukkan port tersebut milik proses lain;
  identitas proses pada saat baseline historis tidak dibuktikan ulang.
  Tidak ada dasar dari hasil ini untuk langsung mengganti build/deploy RAST.
- **Report dibanding host: belum tersedia.** Respons 401 tidak mempunyai data
  mount `/DATA`, direktori AppData, atau pemetaan container, sehingga tidak ada
  kecocokan maupun selisih inventaris API yang dapat dinilai.
- Setelah hambatan autentikasi ditemukan, pekerjaan dihentikan sebelum
  inventaris ulang `/DATA` atau Docker. Snapshot dan backup **4 Desember 2026**
  tetap bukti persiapan sebelumnya, bukan bukti kondisi host pada percobaan ini.
- Tidak ada akses ke cookie/session store, penggunaan token atau password,
  bypass autentikasi, POST login, pembuatan sesi, adopsi/import/handover,
  deploy, restart/reload layanan, perubahan mount, atau lifecycle container.
  Tidak ada penulisan ke `/DATA` maupun konfigurasi host. Hanya dua dokumen
  hasil/checklist yang diubah untuk mencatat blocker; belum di-commit/push
  karena syarat validasi selesai dan terverifikasi belum terpenuhi.

### Yang diperlukan untuk melanjutkan

1. Sediakan **hasil JSON sukses dari GET yang dijalankan melalui sesi admin
   RAST yang sah** pada URL di atas, atau mekanisme akses admin yang telah
   disetujui dan dapat digunakan khusus untuk GET tersebut. Jangan menaruh
   cookie, token, password, atau nilai environment rahasia di dokumen/Git.
2. Jika mekanisme tersebut membutuhkan POST login/pembuatan sesi atau
   perubahan kredensial, diperlukan **persetujuan eksplisit di luar scope
   read-only saat ini** sebelum menjalankannya. Kredensial tidak akan diambil
   dari browser atau database host untuk melewati hambatan ini.
3. Setelah report terautentikasi tersedia, ambil inventaris host baru dalam
   sesi yang sama, bandingkan mount `/DATA`, seluruh direktori AppData yang
   dilaporkan, dan ID/nama/status/mount/port container; catat selisih sebelum
   memutuskan apakah item validasi dapat ditutup. Untuk JSON yang disediakan
   terpisah, catat waktu pengambilan dan jangan mengklaim keserempakan tanpa
   bukti timestamp yang sesuai.

**Belum ada kebutuhan maintenance window yang terbukti dari respons 401.**
Jangan restart/deploy layanan, mereset akun, mengubah konfigurasi, atau
menjalankan migrasi untuk mencoba mengatasi autentikasi dalam sesi ini.