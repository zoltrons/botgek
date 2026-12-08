# Telemetri

## Görev

Süreç içi sayaçlar ve gecikme dağılımları. Panelin `/api/metrics` ucu ve MCP araçları bunları okur. Dış
bir metrik sistemi yoktur.

## Dosyalar

| Dosya | İçerik |
| --- | --- |
| `src/telemetry.rs` | `Metric` tablosu, yardımcı kayıt fonksiyonları, dönüşüm izleri, süreç özeti. |
| `src/benchmarks.rs` | Çevrimdışı kart üretimi karşılaştırması (`#[ignore]`). |

## Nasıl çalışır

- Tek tür: `Metric` (ayrık birleşim): `Conversion(platform_key)`, `Phase(Phase)`,
  `Rest(RouteClass, Rest)`, `Http(HttpHost)`, `Cache(CacheKind, Cache)`, `Db(DbOp)`,
  `Gateway(GatewayEvent)`. Hepsi tek `Mutex<BTreeMap<Metric, Stat>>` içinde tutulur.
- `Stat`: sayı, hata, bayt ve 12 kovalı gecikme dağılımı (avg/p50/p95/p99/max, kova üst sınırından
  yaklaşık; en büyük gözlemle sınırlı).
- Adlar varyantlardan türetilir: `Cache(Webhook, NegativeHit)` → `cache.webhook.negative_hit`. Anlık
  görüntü ilk parçaya göre gruplanır: `{"cache": {"webhook.negative_hit": {...}}}`.
- Kayıt: `count(metric)`, `observe(metric, elapsed, ok)`; kısa yollar `record`, `record_phase`,
  `cache`, `db_op`, `rest`, `rest_time`, `rest_attempt`, `gateway_event`. `PhaseTimer` düşünce süreyi
  kaydeder. `InFlight` upstream isteğini sonuçta kaydeder; sonuçsuz düşürülürse (iptal) sayılmaz.
- Basit sayaçlar atomik kalır: `DISCORD_READY`, `CACHE_HITS`, `OVERLOADS`, `COMMAND_PANICS`,
  `CONVERSION_QUEUE_*`.
- Sayaçlar yeniden başlatmada sıfırlanır.

## Değişmezler

- Etiket olarak kullanıcıdan gelen ya da sınırsız bir değer kullanmayın: yalnızca enum varyantları
  (ve `Rest::Status` için gerçek HTTP durum kodu).
- Dönüşüm izi (`trace`) task-local'dır: `tokio::spawn` edilen görevdeki istek ize girmez.

## Değiştirirken

Yeni ölçüm: ilgili enum'a varyant ekleyin ya da `Metric`'e yeni aile ekleyin; ad ve anlık görüntü
otomatik gelir. Upstream istekleri `track_http` ya da `InFlight` ile sarın, aksi hâlde host sayaçlarında
ve izlerde görünmezler.

## Testler

```sh
cargo test --locked telemetry
cargo test --release --locked offline_card_baseline -- --ignored --nocapture
```
