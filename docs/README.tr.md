<div align="center">

# Refit — Türkçe Kılavuz

**Evrensel Linux Güncelleme İstasyonu, İkon & Özel Boyutlu Xcursor Motoru, Donanım Telemetrisi ve Sistem Uyumu Gözlemevi**

**[English README](../README.md)** · **[Teknik Mimari](ARCHITECTURE.md)** · **[Güvenlik Politikası](../SECURITY.md)** · **[Lisans (GPL-3.0+)](../LICENSE)**

</div>

---

**Refit**, Linux üzerindeki **42 farklı paket yöneticisini, atomik/değişmez (immutable) sistem güncelleyicilerini, geliştirici araç zincirlerini, LVFS donanım yazılımlarını ve masaüstü ikon/imleç/GTK/font paketlerini** tek bir çatı altında birleştirir:
- **GNOME Shell 46–51 Uzantısı (`refit@mo4tal.dev`):** Üst çubuk veya Hızlı Ayarlar yerleşimi, akıllı açılış kapısı (Smart Boot Gate) ve tekilleştirilmiş bildirimler (`0 ms` kompozitör takılması).
- **`refit-gui` (GTK4 + Libadwaita):** Sürüklenebilir detay bölmesi (`GtkPaned`), 4'lü canlı sistem özet kartları, genişletilebilir `AdwExpanderRow` teknik denetçileri ve 4 KiB canlı ham çıktı çekmecesi (GNOME dışında KDE, Hyprland, Sway, Cosmic vb. tüm masaüstlerinde de bağımsız çalışır).
- **`refit-tui` (Ratatui + Crossterm):** 4 kırılım noktalı uyarlanabilir terminal arayüzü, fare ve klavye desteği, tekil (`U`) veya toplu (`u`) kurulum, paket sabitleme (`p`) ve `NO_COLOR=1` erişilebilirlik modu.
- **`refitd` (Session D-Bus Servisi):** İsteğe bağlı (on-demand) başlayan arka plan motoru.

---

## Ekran Görüntüleri

### 1. Genel Bakış Şeridi ve Sürüklenebilir Detay Denetçisi
![Genel Bakış ve Sürüklenebilir Detay Paneli](assets/01-overview-split.png)

### 2. İkon, Özel Boyutlu Xcursor (`14px` Sentez), Tema ve Font Motoru
![İkon, Xcursor ve Tema Denetçisi](assets/02-themes-xcursor.png)

### 3. Düşük Seviye Donanım, DRM/EDID, NVMe, 2.4GHz Kablosuz ve Bluetooth Telemetrisi
![Donanım ve Sürücü Telemetrisi](assets/03-hardware-telemetry.png)

### 4. 28 Kurallı Çok Katmanlı Sistem Uyumu Motoru (165Hz+ Akıcılık & Denetim)
![Sistem Uyumu Matrisi](assets/04-system-harmony.png)

### 5. Otomatik Algılanan 42 Paket Yöneticisi Kataloğu
![42 Paket Yöneticisi Kataloğu](assets/05-providers-catalog.png)

### 6. Canlı 4 KiB Ham Çıktı Akışı ve Otomatik Hata Tanı Çekmecesi
![Canlı Ham Çıktı ve Otomatik Tanı](assets/06-live-raw-log.png)

### 7. Uyarlanabilir Terminal Arayüzü (`refit-tui`)
![Refit Terminal Arayüzü](assets/07-tui-terminal.svg)

---

## Öne Çıkan Özellikler

### 1. İkon ve Özel Piksel Boyutlu Xcursor Güncelleme Motoru
- Yalnızca o an seçili temaları değil; `~/.local/share/icons`, `~/.icons`, `~/.local/share/themes`, `~/.themes` ve `~/.local/share/fonts` altındaki **tüm kurulu paketleri** denetler.
- **Sıfır Tahmin (`git ls-remote` + Git Blob SHA-1):** Klasör değiştirilme tarihine (`mtime`) bakmaz ve GitHub'ın saatlik 60 istekli REST API sınırına takılmaz; tam commit SHA-1 ve `git hash-object` içerik özetleriyle kesin sürüm farkı çıkarır.
- **Kayıpsız `14×14 px` Xcursor Sentezi:** Yukarı akış sürümlerinde (`22px..96px`) bulunmayan özel küçük imleç boyutlarını (ör. `*-14` paketlerindeki `14px` kareler), çok kareli animasyon gecikmelerini ve odak (`xhot`/`yhot`) noktalarını koruyarak saf Rust ile otomatik sentezler.
- **`.tar.zst` Geri Dönüş Yedeği:** Her tema/imleç güncellemesinden önce mevcut klasör `.tar.zst` olarak yedeklenir; tek tıkla önceki haline döndürülebilir.

### 2. Düşük Seviye Donanım ve Sürücü Analizi
- **Saf Rust EDID Ekran Kod Çözücü:** Harici komut çalıştırmadan `/sys/class/drm/*/edid` üzerinden monitör üreticisini, modelini, fiziksel cm/inç boyutunu, üretim yılını ve DRM modlarını okur.
- **GPU & PCIe:** Anlık/maksimum PCIe hat hızı ve genişliği (`GT/s ×16`), VRAM kullanımı, Resizable BAR / SAM açıklığı, sıcaklık, güç tüketimi, Vulkan ICD ve VA-API sürücü bütünlüğü.
- **NVMe, USB 2.4GHz & Bluetooth:** NVMe SSD gerçek donanım firmware revizyonu ve sıcaklığı, kablolu USB ve 2.4GHz kablosuz dongle (`Logitech Bolt/Unifying/Lightspeed`, `Keychron Link`, vb.) hat hızı ve `autosuspend` durumu, Bluetooth kulaklık/çevre birimi ses profilleri ve pil yüzdesi.

### 3. 28 Kurallı Sistem Uyumu Motoru (2.400+ Senaryo)
- **Kesintisiz Yüksek Hz (144Hz/165Hz/240Hz) Geçişi:** Erken çekirdek KMS (`video=`), GDM giriş ekranı (`monitors.xml`), masaüstü oturumu, monitör EDID tavanı ve GTK4/Wayland kare saatini çapraz denetler; oturum açılışında 60Hz → 165Hz ekran kararmasını tek tıkla yedekli olarak onarır.
- **Masaüstü & Çekirdek Tutarlılığı:** Aktif imleç `cursor-size` doğal piksel uyumu, ikon `Inherits=` miras zinciri eksiksizliği, Flatpak `~/.icons` / `xdg-data/icons` kum havuzu erişimi, `vm.max_map_count`, `fs.inotify.max_user_watches`, `zram`/swap, Secure Boot ve `/boot` 0-bayt imaj koruması.

---

## Kurulum

```bash
git clone https://github.com/mo4tal/refit.git
cd refit

# Tüm Rust bileşenlerini derler, EGO paketini üretir ve ~/.local altına kurar:
make install
```

- **GNOME Wayland Kullanıcıları:** Uzantının kabuk tarafından ilk kez tanınması için oturumu bir kez kapatıp açın ve `gnome-extensions enable refit@mo4tal.dev` komutunu çalıştırın.
- **Diğer Masaüstü Ortamları (KDE, Hyprland, Sway vb.):** Oturum kapatmadan doğrudan `refit-gui` veya `refit-tui` komutlarıyla tüm özellikleri kullanabilirsiniz.

### Kaldırma
```bash
make uninstall
```
