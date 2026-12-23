**Türkçe** | [English](README.en.md)

# Gözcü

GNOME için süreç yöneticisi ve sistem monitörü. Rust, GTK 4 ve libadwaita ile yazıldı; arayüz Türkçe, İngilizce, Almanca, Fransızca, İspanyolca, Brezilya Portekizcesi ve Rusça.

![Genel Bakış, iki buçuk dakika öncesi](data/screenshots/overview.png)

## Kurulum

Gözcü [FlatPark](https://flatpark.org/apps/io.github.erenseymen.gozcu/)'ta (x86_64):

```sh
flatpak install https://dl.flatpark.org/io.github.erenseymen.gozcu.flatpakref
```

Bu komut FlatPark deposunu da ekler; güncellemeler `flatpak update` ile gelir.

## Farkı ne?

- **Zamanda geri gider.** Genel Bakış'taki bir grafiğe tıklayın: o anda işlemciyi ve belleği en çok hangi uygulamaların kullandığını, tümleşik ve harici GPU için de ayrı ayrı görürsünüz. "Fan az önce neden coştu?" sorusunun cevabı burada. Grafikler son 10 dakikayı gösterir.
- **Kapalıyken de kaydeder (isteğe bağlı).** Menüden "Arka Planda Kaydet"i açın: pencere kapalıyken de son 10 dakika bellekte tutulur, Gözcü'yü açtığınızda hazırdır. Diske bir şey yazılmaz.
- **Hep göz önünde durabilir (isteğe bağlı).** Menüden "Tepsi Simgesi ve Ekranda Grafik"i açın: işlemci, her GPU, bellek, disk ve ağ, bütün pencerelerin üstünde saydam bir grafikte görünür. En çok işlemci kullanan üç programın adı da yazar. Tutup istediğiniz yere sürükleyin, çift tıklayıp kapatın (tepsi menüsünden geri gelir); isterseniz tepsi menüsünden tıklamaları alttaki pencereye geçirin.
- **Sorunu söyler.** Yüksek kullanım tek başına sorun sayılmaz; çekirdeğin baskı verisine (PSI) bakıp programların gerçekten beklediğini görünce uyarır ve sorumlu uygulamaya götürür.
- **Bellek tükenince bilgisayarı dondurmaz (isteğe bağlı).** Menüden "Bellek Koruması"nı açın: boş bellek ve takas alanı belirlediğiniz sınırın altına inince en çok bellek açacak programı (tarayıcıda yalnızca bir sekmeyi) kapatır ve haber verir. Önce hangilerinin kapanacağını, hangilerine dokunulmayacağını siz seçersiniz. earlyoom'un yerini tutar.
- **Uygulamayı kapatmadan dizginler.** Bir uygulamaya CPU ve bellek sınırı koyabilir (cgroup) ya da onu tümüyle duraklatabilirsiniz.
- **Uygulama düzeyinde düşünür.** Süreçler systemd birimlerine göre gruplanır: tarayıcının 40 süreci tek satırdır. Hizmetler ve kapsayıcılar ayrı görünümdedir.
- **Yazınca süzer.** "Uygulamalar ve Süreçler"deyken doğrudan yazmaya başlayın. Aramaya `:8080` yazın, o portu dinleyen süreci bulun. `system-monitor|gozcu` ikisinden birini, `python & eren` ikisini birden içerenleri gösterir; `&` önceliklidir.
- **Topluca iş yapar.** Ctrl veya Shift ile birden çok satır seçin; hepsini birlikte duraklatın, sonlandırın ya da önceliğini değiştirin.
- **Tıklarken kaymaz.** İmleç listenin üzerinde hareket ederken satırların sırası sabit kalır.
- **Durur, bekler.** `Ctrl+P` ekrandaki her şeyi dondurur, yeniden basınca canlıya döner. Kayıt arkada sürer, grafiklerde boşluk kalmaz.
- **Kısayolları size uyar.** Menüdeki "Klavye Kısayolları"nda bir satıra tıklayıp yeni tuşa basın; tek tek veya topluca varsayılana döndürebilirsiniz.
- **Dizüstünü yormaz.** Uyuyan NVIDIA GPU'yu uyandırmaz; pencere gizliyken seyrek örnekler.
- **Yanlış süreci öldürmez.** Sinyaller pidfd ile ve başlangıç zamanı doğrulanarak gönderilir.

## Kaynaktan kurulum

```sh
sudo apt install cargo libgtk-4-dev libadwaita-1-dev
make build
make install      # ~/.local altına; kaldırmak için: make uninstall
```

Arka planda kayıt, tepsi modu veya bellek koruması açıksa güncellemeden sonra: `systemctl --user daemon-reload && systemctl --user try-restart gozcu.service gozcu-tray.service gozcu-guard.service`

Flatpak olarak: `make flatpak` (`flatpak-builder`, GNOME 51 SDK ve `rust-stable//26.08` eklentisi gerekir), sonra `flatpak run io.github.erenseymen.gozcu`. Bağımlılıklar değişince `flatpak/cargo-sources.py` yeniden çalıştırılır.

Flatpak dışında GTK 4.16+, libadwaita 1.7+, Rust 1.92+ ve systemd gerekir.

## Sınırları

- Süreç başına ağ kullanımı gösterilmez: çekirdek bunu root yetkisi olmadan vermez.
- Başka kullanıcıların süreçlerinde disk, GPU ve port bilgisi görünmez (`?`).
- Intel GPU kullanımı yalnızca sizin programlarınızın toplamıdır.
- Bellek sütunu paylaşılan sayfaları saymaz (RSS − paylaşılan).
- Boyutlar 1000'in katlarıyla gösterilir (1 GB = 1.000.000.000 bayt), GNOME'un geri kalanında olduğu gibi.
- Ağaç görünümünde her satır, altındaki süreçlerin toplamını da içerir.
- CPU yüzdesi tüm makineye göredir: 12 iş parçacıklı bir işlemcide tek çekirdeği dolduran süreç %8 görünür.
- Arka plan kaydı 10 saniyede bir örnek alır ve NVIDIA GPU'yu içermez: onu izlemek uyumasını engelleyebilir.
- Bellek Koruması yalnızca sizin programlarınızı kapatabilir ve oturumunuz açıkken çalışır; root'un veya kapsayıcıların süreçlerine dokunamaz.
- Tepsi simgesi için GNOME'da AppIndicator eklentisi gerekir (Ubuntu'da kurulu gelir). Ekrandaki grafik XWayland kullanır: Wayland, pencerelerin üstte kalmasına izin vermez.
- Flatpak paketi korumalı alanın dışına çıkma izni ister (`org.freedesktop.Flatpak`): içeriden diğer süreçler görünmez. Pencere korumalı alanda kalır; veri toplama ve süreç kapatma dışarıda çalışır.

## Geliştirme

`cargo test` testleri çalıştırır; Türkçesi eksik arayüz metni varsa test başarısız olur (`po/tr.po`).

Almanca, Fransızca, İspanyolca, Portekizce ve Rusça çevirileri yapay zekâ yazdı; ana dili konuşan biri henüz gözden geçirmedi. Düzeltmelerinizi bekliyoruz: `po/` içindeki dosyayı düzenleyin. Orada eksik olan metin İngilizce görünür. Yeni bir dil için `.po` dosyasını `src/i18n.rs` içindeki `LANGS` listesine ekleyin.

| Yer | Görev |
|---|---|
| `src/collect/` | Çekirdekten veri okuma; GTK'sız, ayrı iş parçacığında |
| `src/model.rs` | Uygulama eşleştirme, geçmiş, bulgular |
| `src/actions.rs` | Sinyal, öncelik, sınır, port arama |
| `src/daemon.rs` | Penceresiz kayıt (`gozcu --daemon`), geçmişi soketten verme |
| `src/guard.rs` | Bellek tükenince program kapatma (`gozcu --guard`) |
| `src/host.rs` | Flatpak içinden dışarıya erişim (`--serve`, `--collect`) |
| `src/service.rs` | Penceresiz çalışan hizmetleri açıp kapatma |
| `src/tray/` | Tepsi simgesi ve ekrandaki grafik (`gozcu --tray`) |
| `src/ui/` | Arayüz |

Hata ayıklama derlemesi testler için D-Bus eylemleri sunar (`src/ui/mod.rs`, `debug_actions`), örneğin
`gapplication action io.github.erenseymen.gozcu shot "'/tmp/a.png'"`.

Lisans: GPL-3.0-or-later
