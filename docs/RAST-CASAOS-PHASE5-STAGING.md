# Uji registrasi dan detach CasaOS di staging

**Gate adopsi dan detach lulus untuk satu aplikasi dummy di VM CasaOS nyata.**
Hasil di bawah berlaku untuk alur API tersebut, bukan untuk seluruh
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
