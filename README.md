# Gözcü

GNOME için süreç yöneticisi ve sistem monitörü. Rust, GTK 4 ve libadwaita ile yazıldı; arayüz Türkçe ve İngilizce.

## Farkı ne?

- **Zamanda geri gider.** Genel Bakış'taki bir grafiğe tıklayın: o anda işlemciyi ve belleği en çok hangi uygulamaların kullandığını görürsünüz. "Fan az önce neden coştu?" sorusunun cevabı burada. Grafikler son 5 dakikayı gösterir.
- **Sorunu söyler.** Yüksek kullanım tek başına sorun sayılmaz; çekirdeğin baskı verisine (PSI) bakıp programların gerçekten beklediğini görünce uyarır ve sorumlu uygulamaya götürür.
- **Uygulamayı kapatmadan dizginler.** Bir uygulamaya CPU ve bellek sınırı koyabilir (cgroup) ya da onu tümüyle duraklatabilirsiniz.
- **Uygulama düzeyinde düşünür.** Süreçler systemd birimlerine göre gruplanır: tarayıcının 40 süreci tek satırdır. Hizmetler ve kapsayıcılar ayrı görünümdedir.
- **Portu arar.** Aramaya `:8080` yazın, o portu dinleyen süreci bulun.
- **Tıklarken kaymaz.** İmleç listenin üzerinde hareket ederken satırların sırası sabit kalır.
- **Durur, bekler.** `P` ekrandaki her şeyi dondurur, yeniden `P` canlıya döner. Kayıt arkada sürer, grafiklerde boşluk kalmaz.
- **Dizüstünü yormaz.** Uyuyan NVIDIA GPU'yu uyandırmaz; pencere gizliyken seyrek örnekler.
- **Yanlış süreci öldürmez.** Sinyaller pidfd ile ve başlangıç zamanı doğrulanarak gönderilir.

## Kurulum

```sh
sudo apt install cargo libgtk-4-dev libadwaita-1-dev
make build
make install      # ~/.local altına; kaldırmak için: make uninstall
```

GTK 4.16+, libadwaita 1.7+, Rust 1.92+ ve systemd gerekir.

## Sınırları

- Süreç başına ağ kullanımı gösterilmez: çekirdek bunu root yetkisi olmadan vermez.
- Başka kullanıcıların süreçlerinde disk, GPU ve port bilgisi görünmez (`?`).
- Intel GPU kullanımı yalnızca sizin programlarınızın toplamıdır.
- Bellek sütunu paylaşılan sayfaları saymaz (RSS − paylaşılan).
- CPU yüzdesi tüm makineye göredir: 12 iş parçacıklı bir işlemcide tek çekirdeği dolduran süreç %8 görünür.
- Flatpak paketi yok: korumalı alan diğer süreçleri görmeyi engeller.

## Geliştirme

`cargo test` testleri çalıştırır; çevrilmemiş arayüz metni varsa test başarısız olur (`po/tr.po`).

| Yer | Görev |
|---|---|
| `src/collect/` | Çekirdekten veri okuma; GTK'sız, ayrı iş parçacığında |
| `src/model.rs` | Uygulama eşleştirme, geçmiş, bulgular |
| `src/actions.rs` | Sinyal, öncelik, sınır, port arama |
| `src/ui/` | Arayüz |

Hata ayıklama derlemesi testler için D-Bus eylemleri sunar (`src/ui/mod.rs`, `debug_actions`), örneğin
`gapplication action io.github.erenseymen.gozcu shot "'/tmp/a.png'"`.

Lisans: GPL-3.0-or-later
