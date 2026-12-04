# Uji adopsi CasaOS di staging

**Gate adopsi dan detach aplikasi serta regresi ownership mount lulus di
staging. Adopsi mount dengan provenance CasaOS nyata belum terbukti.**
Uji aplikasi memakai aplikasi dummy di VM CasaOS nyata. Hasil tersebut berlaku
untuk alur API aplikasi, bukan untuk seluruh
[Phase 5](RAST-CASAOS-REPLACEMENT-PLAN.md) dan bukan izin cutover. Uji ini tidak
mencakup handover lifecycle, rollback setelah handover, atau penghapusan CasaOS.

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
