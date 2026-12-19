# Handler

## Görev

Discord gateway olaylarını karşılar: mesajlar, etkileşimler, tepkiler. Link dönüştürmeyi kuyruğa verir, AI
sohbetini tetikler. Kart silme yetki kararı (`may_delete_card`, `can_manage_messages`) burada; Apps → Sil komutu kullanır.

## Dosyalar

`src/handler.rs`: `Handler` yapısı ve serenity `EventHandler` uygulaması.

## Girdi ve çıktı

- Girdi: serenity olayları (`ready`, `message`, `interaction_create`, `shard_stage_update`).
- Çıktı: `converters::enqueue_message` çağrısı, AI yanıtı mesajı, silinen kart mesajı.

`Handler` şunları taşır: paylaşılan `AppSettings` (`Arc<RwLock<_>>`), `Config`, paylaşılan `reqwest::Client`
ve `Http`.

## Nasıl çalışır

### `message`

1. Botun kendi mesajları, webhook mesajları ve `Regular`/`InlineReply` dışındaki türler atlanır.
2. Mesajda `://` yok, bot etiketlenmemiş ve yanıt değilse hiçbir akış tetiklenemez. Ayar çözümleme atlanır.
4. Etkin ayarlar `get_message_settings(guild, channel, thread_parent)` ile çözülür.
5. Yazar botsa: `respond_to_bots` açık ve `claim_bot_source` (5 dk içinde
   aynı mesaj bir kez) geçerse dönüşüm kuyruğa girer. Taklit zorla kapatılır ve AI hiç çalışmaz.
6. Normal kullanıcı: önce `enqueue_message`, sonra `ai_chat` modülü açıksa `reply_with_ai`.

### AI tetikleme

`should_trigger_ai_chat` kuralları sırayla:

1. Mesaj botun bir çıktısına (kart, embed, feed kaydı, komut yanıtı) yanıtsa tetiklenmez (etiket olsa bile).
2. Botun AI sohbet yanıtına yanıtsa tetiklenir.
3. Yanıt değilse ama bot etiketliyse tetiklenir.
4. Diğer durumlar tetiklemez.

Ucuz kontroller (rol, boş istem, kapasite yuvası) bekleme süresi ve bütçe tüketilmeden önce yapılır.
Sınırlar:

| Sınır | Değer |
| --- | --- |
| Kullanıcı başına bekleme | 3 sn |
| Bütçe penceresi | 10 sn |
| Pencere başına global istek | 20 |
| Pencere başına sunucu isteği | 5 |
| Süreç genelinde eşzamanlı AI isteği | 2 (`ai::has_capacity`) |

Model çıktısı gönderilmeden önce `sanitize_mentions` ile `@everyone`, `@here` ve rol etiketleri sıfır
genişlikli boşlukla etkisizleştirilir. Sağlayıcı hataları `ai_error_notice` ile sır içermeyen sabit
metinlere çevrilir.

### Kart silme yetkisi

Kartlar Apps → Sil mesaj komutuyla silinir (`commands::delete_card`); tepki dinlenmez, tepki intent'leri
istenmez. Yetkili olanlar: kartı paylaşan kullanıcı (`store` kaydından) ya da kanalda mesaj yönetme izni
olan üye. Thread izinleri üst kanaldan gelir; `can_manage_messages` thread'leri `guild.threads` içinde de arar.

### `message_update` ve `message_delete`

Kart, kaynağını `store` kaydındaki `source_id` ile tanır. Mantık `converters/tracking.rs` içindedir:

- Kaynak silinirse (`message_delete`, `message_delete_bulk`) kart da silinir.
- Kaynak düzenlenirse yalnızca gerçek düzenlemeler (`edited_timestamp` dolu) ve son 1 saatteki mesajlar
  işlenir. Bağlantı değişmediyse hiçbir şey olmaz. Değiştiyse eski kart silinir, yeni bağlantı varsa
  mesaj REST'ten alınıp normal kuyruktan dönüştürülür. AI sohbeti tetiklenmez.
- Dönüşüm sürerken değişiklik işaretlenir. Olay, işin bitmesini bekler. Silme önceliklidir.
  Güncel REST sürümüyle uyuşmayan düzenleme atlanır. Eski kart silinemezse yenisi gönderilmez.
- Bot yalnızca düzenlenmemiş, eksiz ve çıkartmasız kaynağı yeniden doğrulayıp siler.
  Bilerek silinen mesajın kartı korunur. Silme başarısızsa kaynak eşlemesi kaydedilir.

### `interaction_create`

Slash, mesaj komutu, bileşen ve modal etkileşimleri `commands::handle`a verilir; o işleyiciyi ayrı görevde koşturur, panikleri yakalar. Bkz.
[commands.md](commands.md).

## Değişmezler

- Bot çıktısına verilen yanıt AI sohbetini tetiklemez; kuralın tek yeri `builtin::is_bot_output`. Botun
  sohbet mesajı yalnızca düz metin AI yanıtıdır: metinsiz her bot mesajı (V2 kart, embed, ek), komut
  yanıtı ve bileşenli mesaj çıktıdır; taklit kartları kalıcı kayıttan tanınır. Bot adına yeni bir mesaj
  türü çoğunlukla kendiliğinden kapsanır; yalnızca komut yanıtı olmayan, bileşensiz düz metin bir çıktı eklerseniz
  onu kart kaydına yazın, yoksa AI yanıtı sayılır.
- Yanıt referansı `soft_reply` ile kurulur: hedef mesaj silinmişse Discord isteği reddetmez, yanıt normal
  mesaj olarak gider.
- Bot kaynaklı dönüşümde taklit yoktur.
- `discord_thread_parent` thread ayarlarının üst kanaldan miras alınmasını sağlar. Kategori kapsamı yoktur.

## Değiştirirken

- Yeni gateway olayı: `EventHandler` uygulamasına ekleyin, gerekirse `main.rs` içindeki intent listesini
  genişletin.
- AI sınırlarını değiştirirken [ai.md](ai.md) içindeki istemci sınırlarıyla çakışmadığına bakın.
- Mesaj akışının ilk adımlarına pahalı iş koymayın. Sıradan sohbet mesajı için erken dönüş bilinçli bir
  performans kararıdır.

## Testler

`cargo test --locked handler`: AI bekleme süresi, mention temizleme, dönüşüm mesajı tanıma, hata
bildirimlerinin sızıntısız olması.
