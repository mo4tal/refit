<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/refit-banner-tr.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/refit-banner-tr.svg">
  <img alt="Refit — Evrensel Linux Güncelleme İstasyonu" src="assets/refit-banner-tr.svg" width="100%">
</picture>

<br/>

[![Lisans: GPL-3.0+](https://img.shields.io/badge/Lisans-GPL--3.0+-6366f1?style=for-the-badge)](../LICENSE)
[![GNOME Shell](https://img.shields.io/badge/GNOME_Shell-46%E2%80%9351-4A86CF?style=for-the-badge&logo=gnome&logoColor=white)](../extension/metadata.json)
[![GTK4 + Libadwaita](https://img.shields.io/badge/Aray%C3%BCz-GTK4_%2B_Adwaita_%2B_TUI-8b5cf6?style=for-the-badge)](#ekran-görüntüleri)
[![Rust](https://img.shields.io/badge/Motor-Rust_2024-f97316?style=for-the-badge&logo=rust&logoColor=white)](../Cargo.toml)
[![Ekosistem](https://img.shields.io/badge/Paket_Y%C3%B6neticisi-30_Destekli-10b981?style=for-the-badge)](../README.md#30-supported-ecosystems)

<br/>

**[English README](../README.md)** · **Türkçe Kılavuz** · **[Teknik Mimari](ARCHITECTURE.md)** · **[Güvenlik Politikası](../SECURITY.md)**

</div>

---

## Refit Nedir?

Linux kullanırken sistem paketleri, Flatpak, AUR, geliştirici araçları, donanım yazılımları ve özel ikon/imleç paketleri için ayrı ayrı terminal komutları takip etmek zorunda kalmamak için tasarlandı.

**Refit**, **30 Arch/CachyOS, evrensel ve geliştirici paket yöneticisini, donanım yazılımlarını (`fwupd`), masaüstü ikon/imleç/GTK/yazı tipi paketlerini, şişkinlik önleyici (anti-bloat) geçici bağımlılık temizliğini, derin uygulama keşfi ve geri alınabilir disk bakımını, düşük seviye donanım tanısını ve 29 kurallı Sistem Uyumu denetimini** tek bir sade, anlaşılır ve geri alınabilir merkezde toplar — **sıfır telemetri**, **sıfır arka plan ağırlığı**.

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>🧩 GNOME Shell Uzantısı</h3>
      <b>Sakin ve göz yormayan gösterge.</b> Üst çubukta veya Hızlı Ayarlar içinde yaşar (GNOME 46–51), özel Refit durum simgesiyle yalnızca gerçek güncellemelerde haber verir; tek tıkla arka planda günceller veya Refit uygulamasını açar.
    </td>
    <td width="50%" valign="top">
      <h3>🖥️ Masaüstü Uygulaması (<code>refit-gui</code>)</h3>
      <b>Modern GTK4 + Libadwaita arayüzü.</b> GNOME dışında KDE, Hyprland, Sway, Cosmic dahil tüm masaüstlerinde çalışır. Sol altta düzenli Sistem Durumu kartı, sade Türkçe etiketler, sürüklenebilir detay paneli ve canlı çıktı çekmecesi sunar.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>⌨️ Terminal Arayüzü (<code>refit-tui</code>)</h3>
      <b>Hızlı Ratatui terminal uygulaması.</b> SSH veya yerel terminalde tam fare ve klavye desteği, sol altta Sistem Durumu kutusu, tekil (<code>U</code>) veya toplu (<code>u</code>) güncelleme, sabitleme (<code>p</code>), geri dönüş (<code>R</code>) ve <code>NO_COLOR=1</code> erişilebilirlik modu.
    </td>
    <td width="50%" valign="top">
      <h3>⚡ İsteğe Bağlı Motor (<code>refitd</code>)</h3>
      <b>Sürekli çalışan root servisi yok.</b> Yalnızca gerektiğinde Session D-Bus üzerinden (<code>dev.mo4tal.Refit</code>) uyanır, <code>SCHED_IDLE</code> önceliğiyle 165Hz/240Hz masaüstünü hiç takmadan tarar ve güncelleme öncesi otomatik yedek alır.
    </td>
  </tr>
</table>

---

## Ekran Görüntüleri

### 1. Genel Bakış, Sol Alt Sistem Durumu Kartı ve Sürüklenebilir Detay Paneli
Sol altta **Kök Disk (`/`) doluluk çubuğu, `/boot` alanı, sistem yedeği (Snapper/Timeshift) ve etkin paket kaynaklarını** tek bakışta gösteren düzenli Sistem Durumu kartı; sade Türkçe güncelleme etiketleri ve güvenlik kilidi açıklamaları.

<p align="center">
  <img src="assets/01-overview-split.png" alt="Genel Bakış, Sistem Durumu Kartı ve Detay Paneli" width="100%">
</p>

### 2. İkon, Özel Boyutlu Xcursor (`14px` Sentez), Tema ve Yazı Tipi Motoru
Yalnızca o an seçili temaları değil, `~/.local/share/icons`, `~/.icons`, `~/.local/share/themes` ve `~/.local/share/fonts` altındaki tüm kurulu paketleri izler; özel küçük imleç boyutlarını (`14px` vb.) güncelleme sırasında kayıpsız korur ve `.tar.zst` geri dönüş yedeği alır.

<p align="center">
  <img src="assets/02-themes-xcursor.png" alt="İkon, Xcursor ve Tema Denetçisi" width="100%">
</p>

### 3. Düşük Seviye Donanım, DRM/EDID, NVMe, 2.4GHz Kablosuz ve Bluetooth Telemetrisi
Ekran EDID tavanı, GPU PCIe hat hızı ve Resizable BAR, NVMe firmware revizyonu, kablolu/2.4GHz USB alıcıları ve Bluetooth cihaz pil/profil bilgileri.

<p align="center">
  <img src="assets/03-hardware-telemetry.png" alt="Donanım ve Sürücü Telemetrisi" width="100%">
</p>

### 4. 29 Kurallı Çok Katmanlı Sistem Uyumu Motoru
GDM giriş ekranı ile oturum yenileme hızı eşitlemesi (`60Hz → 165Hz` ekran kararmasını önleme), imleç boyut uyumu, Flatpak `~/.icons` erişimi, çekirdek bellek/izleyici sınırları, `0700` kök erişimli `/boot` ESP Limine/BLS doğrulaması ve **bağımsız Haskell dinamik kütüphane yığını tespiti** — tek tıkla yedekli onarım ile.

<p align="center">
  <img src="assets/04-system-harmony.png" alt="Sistem Uyumu Matrisi" width="100%">
</p>

### 5. Önce Kurulu Kaynaklar — Temiz 30 Ekosistem Yöneticisi
Yalnızca bilgisayarınızda kurulu olan paket yöneticileri en üstte aç/kapat anahtarlarıyla görünür; AUR `--removemake` ve güncelleme sonrası geçici bağımlılık temizliği politikaları doğrudan buradan yönetilir. Kurulu olmayan kaynaklar kafa karıştırmadan altta kapalı bölümde tutulur.

<p align="center">
  <img src="assets/05-providers-catalog.png" alt="Kurulu Paket Yöneticileri Kataloğu" width="100%">
</p>

### 6. Canlı 4 KiB Ham Çıktı Akışı ve Otomatik Hata Tanı Çekmecesi
Güncelleme komutlarının gerçek zamanlı çıktısını kilitlenmeden gösterir ve olası hataları 12 sınıfta otomatik analiz eder.

<p align="center">
  <img src="assets/06-live-raw-log.png" alt="Canlı Ham Çıktı ve Otomatik Tanı" width="100%">
</p>

### 7. Uyarlanabilir Terminal Arayüzü (`refit-tui`)
Sol altta aynı düzenli **Sistem Durumu** kutusu, açık `[x]` / `[=]` / `[P]` işaretçileri ve net Türkçe ayrıntılar.

<p align="center">
  <img src="assets/07-tui-terminal.svg" alt="Refit Terminal Arayüzü" width="100%">
</p>

---

## Sık Sorulanlar

- **Bazı sistem paketlerinin yanında neden kilit simgesi var?**
  Arch / CachyOS / Tumbleweed gibi yuvarlanan dağıtımlarda tek bir çekirdek veya sistem kütüphanesini yarım güncellemek (`partial upgrade`) sistemin açılmamasına yol açabilir. Refit bu paketleri güvenlik için birlikte günceller.
- **Özel `14px` imleç paketim güncellenince bozulur mu?**
  Hayır. Refit saf Rust ile Xcursor ikili dosyalarını ayrıştırır, kaynak arşivde olmayan `14px` gibi özel boyutları animasyon gecikmeleriyle birlikte kayıpsız yeniden üretir ve eskisini `.tar.zst` olarak yedekler.
- **AUR derlemeleri neden geçici derleyici/bağımlılık (`ghc`, `haskell-*`, `meson`, `vala`, `cmake`) bırakmıyor?**
  Refit varsayılan olarak `paru` ve `yay` çağrılarına `--removemake` ekler (`remove_aur_makedepends`) ve her `pacman`/AUR güncellemesi öncesi-sonrası yetim farkını (`pacman -Qdttq`) karşılaştırarak güncelleme sırasında boşa çıkan geçici `--asdeps` paketlerini otomatik temizler (`auto_prune_new_orphans`); önceden kurulu araçlara (`dkms` vb.) dokunmaz.
- **Neden her gün onlarca `haskell-*` paketi güncelleme alıyor?**
  Arch/CachyOS `[extra]` deposundaki `pandoc-cli` gibi dinamik bağlı CLI araçları tek başına `ghc-libs` ve 200+ `haskell-*` paketini (~500 MiB) sisteme çeker ve neredeyse her gün yeniden derlenir. Refit'in saf Rust `/var/lib/pacman/local` bağımlılık grafiği analizörü, başka hiçbir uygulamanın kullanmadığı bu yığını (açık `ghc`/`stack` kurulu geliştiricilere ve sanal `%PROVIDES%` bağımlılıklarına dokunmadan) saptar ve hem *Sistem Uyumu* hem *Temizlik* ekranında tek tıkla kaldırma sunar.
- **Güncelleme sonrası sorun çıkarsa ne yaparım?**
  *Geçmiş ve Geri Dönüş* sekmesinden her güncelleme öncesinde otomatik oluşturulan geri dönüş noktasına (Snapper / tema yedeği / sürüm kaydı) tek tıkla dönebilirsiniz.

---

## Kurulum

```bash
git clone https://github.com/mo4tal/refit.git
cd refit

# Rust bileşenlerini derler, özel Refit logosunu kurar, EGO paketini üretir ve ~/.local altına yükler:
make install
```

- **GNOME Wayland Kullanıcıları:** Uzantının ilk kez tanınması için oturumu bir kez kapatıp açın ve `gnome-extensions enable refit@mo4tal.dev` komutunu çalıştırın.
- **Diğer Masaüstü Ortamları (KDE, Hyprland, Sway vb.):** Oturum kapatmadan doğrudan `refit-gui` (uygulama menüsünde **Refit**) veya `refit-tui` ile hemen kullanabilirsiniz.

### Kaldırma
```bash
make uninstall
```
