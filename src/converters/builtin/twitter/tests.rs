use super::*;
use serde_json::json;

fn engine() -> EngineSettings {
    EngineSettings {
        auto_translate: true,
        show_quote: true,
        ..EngineSettings::default()
    }
}

fn fx(json: &serde_json::Value) -> BuiltinPost {
    let tweet: FxTweet = serde_json::from_value(json.clone()).unwrap();
    fx_to_post(&tweet, "https://x.com/kullanici/status/1", &engine())
}

fn vx(json: &serde_json::Value) -> BuiltinPost {
    let tweet: VxTweet = serde_json::from_value(json.clone()).unwrap();
    vx_to_post(&tweet, "https://x.com/kullanici/status/1", &engine())
}

fn post(lang: &str, text: &str) -> BuiltinPost {
    let mut post = BuiltinPost::new(
        Platform::Twitter,
        "https://x.com/kullanici/status/1",
        Author::new("Kullanıcı", "kullanici"),
    );
    post.language = Some(lang.to_string());
    post.text = text.to_string();
    // Fx verisi gibi: görüntülenme var, Vx boşluğu yok.
    post.stats.views = Some(1);
    post
}

fn translated(lang: &str, text: &str) -> BuiltinPost {
    let mut post = post(lang, text);
    post.translation = Some(Translation {
        source: Some(lang.to_string()),
    });
    post
}

type Reply = Result<BuiltinPost, String>;
type TimedReply = (u64, Reply);

async fn after(ms: u64, result: Reply) -> Reply {
    tokio::time::sleep(Duration::from_millis(ms)).await;
    result
}

#[test]
fn fx_payload_maps_every_field() {
    let post = fx(&json!({
        "url": "https://twitter.com/kullanici/status/1",
        "text": "Hello https://t.co/medya",
        "lang": "en",
        "created_timestamp": 1_714_998_896,
        "author": { "name": " ", "screen_name": "kullanici", "verification": { "verified": true } },
        "likes": 1, "retweets": 2, "replies": 3, "quotes": 4, "views": 5,
        "community_note": { "text": " Readers added context " },
        "replying_to": "calif_io", "replying_to_status": "21",
        "media": { "all": [
            { "type": "photo", "url": "https://pbs.twimg.com/media/A.jpg?name=orig" },
            { "type": "video", "url": "https://v/hi.mp4", "duration": 13.65, "formats": [
                { "url": "https://v/x.m3u8", "container": "m3u8", "bitrate": 99_000_000 },
                { "url": "https://v/lo.mp4", "container": "mp4", "bitrate": 288_000 },
                { "url": "https://v/hi.mp4", "container": "mp4", "bitrate": 10_368_000 }
            ]},
            { "type": "gif", "url": "https://video.twimg.com/tweet_video/G.mp4" },
            { "type": "unknown", "url": "https://v/skip" }
        ]}
    }));
    assert_eq!(post.url, "https://x.com/kullanici/status/1");
    assert_eq!(post.text, "Hello");
    assert_eq!(
        post.author.name, "kullanici",
        "boş ad kullanıcı adına düşer"
    );
    assert!(post.author.verified);
    assert_eq!(
        (
            post.stats.replies,
            post.stats.reposts,
            post.stats.likes,
            post.stats.quotes,
            post.stats.views
        ),
        (3, 2, 1, 4, Some(5))
    );
    assert_eq!(
        post.community_note.as_deref(),
        Some("Readers added context")
    );
    assert_eq!(
        post.reply_to.unwrap().url,
        "https://x.com/calif_io/status/21"
    );
    let urls: Vec<_> = post
        .media
        .iter()
        .map(|m| (m.kind, m.url.as_str()))
        .collect();
    assert_eq!(
        urls,
        [
            (
                MediaKind::Image,
                "https://pbs.twimg.com/media/A.jpg?name=orig"
            ),
            (MediaKind::Video, "https://v/hi.mp4"),
            (MediaKind::Gif, "https://video.twimg.com/tweet_video/G.mp4"),
        ]
    );
    assert_eq!(post.media[1].duration, Some(14));
}

#[test]
fn fx_article_becomes_link_card() {
    let post = fx(&json!({
        "text": "https://x.com/i/article/21",
        "article": {
            "id": "21",
            "title": "Update Preview ",
            "preview_text": "Buffs,\nnerfs",
            "cover_media": {"media_info": {"original_img_url": "https://pbs.twimg.com/media/H.jpg"}}
        }
    }));
    let card = post.link_preview.unwrap();
    assert_eq!(card.url, "https://x.com/i/article/21");
    assert_eq!(card.title.as_deref(), Some("Update Preview"));
    assert_eq!(card.description.as_deref(), Some("Buffs, nerfs"));
    assert_eq!(
        card.image.as_deref(),
        Some("https://pbs.twimg.com/media/H.jpg")
    );
}

#[test]
fn fx_translation_needs_grok_and_a_foreign_language() {
    let cases = [
        ("de", Some("grok"), "Herkese günaydın"),
        ("de", Some("xai"), "Herkese günaydın"),
        ("de", Some("deepl"), "Guten Morgen"),
        ("de", None, "Guten Morgen"),
        ("tr", Some("grok"), "Guten Morgen"),
        ("en", Some("grok"), "Guten Morgen"),
    ];
    for (lang, provider, expected) in cases {
        let post = fx(&json!({
            "text": "Guten Morgen", "lang": lang,
            "translation": { "text": "Herkese günaydın https://t.co/x", "source_lang": "de", "provider": provider }
        }));
        assert_eq!(post.text, expected, "{lang} {provider:?}");
    }
    let quoted = fx(&json!({
        "text": "Bak", "lang": "en",
        "quote": { "id": "9", "author": { "screen_name": "q" }, "text": "こんにちは", "lang": "ja",
                   "translation": { "text": "Merhaba", "provider": "grok" } }
    }));
    let quote = quoted.quote.unwrap();
    assert_eq!(
        (quote.url.as_str(), quote.text.as_str()),
        ("https://x.com/q/status/9", "Merhaba")
    );
}

#[test]
fn vx_payload_maps_every_field() {
    let post = vx(&json!({
        "tweetID": "1", "tweetURL": "", "text": "a &amp; b", "user_name": "Ad", "user_screen_name": "ad",
        "date_epoch": 7, "likes": 12, "retweets": 3, "replies": 4, "lang": "de",
        "communityNote": "  ",
        "media_extended": [
            { "url": "https://p/i.jpg", "type": "image", "size": { "width": 1200, "height": 800 } },
            { "url": "https://v/v.mp4", "type": "video", "duration_millis": 13_650 },
            { "url": "https://v/g.mp4", "type": "gif" },
            { "url": "https://v/s", "type": "audio" }
        ],
        "translation": { "text": "x &amp; y", "source_language": "de" },
        "qrt": { "text": "alıntı", "user_screen_name": "q", "qrt": null }
    }));
    assert_eq!(post.url, "https://x.com/ad/status/1");
    assert_eq!(post.text, "x & y");
    assert_eq!(
        (
            post.stats.likes,
            post.stats.reposts,
            post.stats.replies,
            post.stats.views
        ),
        (12, 3, 4, None)
    );
    assert!(post.community_note.is_none());
    let kinds: Vec<_> = post.media.iter().map(|m| m.kind).collect();
    assert_eq!(kinds, [MediaKind::Image, MediaKind::Video, MediaKind::Gif]);
    assert_eq!(post.media[1].duration, Some(14));
    assert_eq!(post.quote.unwrap().text, "alıntı");

    let retweet = vx(
        &json!({ "text": "", "retweet": { "text": "iç", "user_screen_name": "a", "qrt": { "text": "q" } } }),
    );
    assert_eq!(retweet.text, "iç");
    assert!(
        retweet.quote.is_none(),
        "retweet içinde alıntı zinciri gösterilmez"
    );
}

#[derive(Clone, Copy)]
enum Want {
    Text(&'static str, bool),
    Err,
}

#[tokio::test(start_paused = true)]
async fn acquire_merges_sources() {
    let ok = |text: &str| Ok(post("en", text));
    let de = || Ok(post("de", "Guten Morgen"));
    let de_tr = || Ok(translated("de", "Günaydın"));
    let err = |msg: &str| Err(msg.to_string());
    // (ana, dil ekli, yedek, beklenen metin ve önbelleğe uygunluk)
    type AcquireCase = (
        &'static str,
        TimedReply,
        Option<TimedReply>,
        TimedReply,
        Want,
    );
    let cases: Vec<AcquireCase> = vec![
        (
            "çeviri gerekmez",
            (10, ok("fx")),
            Some((2_000, ok("tr"))),
            (10, err("-")),
            Want::Text("fx", true),
        ),
        (
            "çeviri bütçede",
            (10, de()),
            Some((80, de_tr())),
            (10, err("-")),
            Want::Text("Günaydın", true),
        ),
        (
            "çeviri geç",
            (10, de()),
            Some((3_000, de_tr())),
            (10, err("-")),
            Want::Text("Guten Morgen", false),
        ),
        (
            "çeviri henüz yok",
            (10, de()),
            Some((40, de())),
            (10, err("-")),
            Want::Text("Guten Morgen", false),
        ),
        (
            "dil ekli önce",
            (250, de()),
            Some((10, de_tr())),
            (10, err("-")),
            Want::Text("Günaydın", true),
        ),
        (
            "ana hata",
            (5, err("fx 500")),
            None,
            (5, ok("vx")),
            Want::Text("vx", false),
        ),
        (
            "ana yavaş",
            (3_000, ok("fx")),
            None,
            (10, ok("vx")),
            Want::Text("vx", false),
        ),
        (
            "ana sabırda",
            (60, ok("fx")),
            None,
            (5, ok("vx")),
            Want::Text("fx", true),
        ),
        (
            "yedek hata, ana gelir",
            (150, ok("fx")),
            None,
            (5, err("vx")),
            Want::Text("fx", true),
        ),
        (
            "hepsi hata",
            (5, err("fx 500")),
            Some((5, err("tr"))),
            (5, err("vx 404")),
            Want::Err,
        ),
    ];
    for (name, primary, tr, fallback, want) in cases {
        let started = tokio::time::Instant::now();
        let result = acquire(
            &engine(),
            after(primary.0, primary.1),
            tr.map(|(ms, r)| after(ms, r)),
            after(fallback.0, fallback.1),
        )
        .await;
        assert!(
            started.elapsed() <= TRANSLATION_BUDGET,
            "{name}: kart bekletilmemeli"
        );
        match (want, result) {
            (Want::Text(text, cacheable), Ok(fetched)) => {
                assert_eq!(
                    (fetched.post.text.as_str(), fetched.cacheable),
                    (text, cacheable),
                    "{name}"
                );
            }
            (Want::Err, Err(error)) => assert!(
                error.contains("fx 500") && error.contains("vx 404"),
                "{name}"
            ),
            (_, other) => panic!("{name}: {:?}", other.map(|f| f.post.text)),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn untranslated_quote_waits_for_the_translation() {
    let mut plain = post("en", "Bak");
    plain.quote = Some(Box::new(post("ja", "こんにちは")));
    let mut done = post("en", "Bak");
    done.quote = Some(Box::new(translated("ja", "Merhaba")));
    let fetched = acquire(
        &engine(),
        after(10, Ok(plain)),
        Some(after(60, Ok(done))),
        after(10, Err("-".into())),
    )
    .await
    .unwrap();
    assert_eq!(fetched.post.quote.unwrap().text, "Merhaba");
    assert!(fetched.cacheable);
}

#[tokio::test(start_paused = true)]
async fn late_translation_completes_missing_parts() {
    let mut with_quote = post("en", "English");
    with_quote.quote = Some(Box::new(post("ja", "すごい")));
    let mut quote_done = with_quote.clone();
    quote_done.quote = Some(Box::new(translated("ja", "Harika")));
    let mut linked = post("ja", "この記事");
    linked.link_preview = Some(LinkPreview {
        url: "https://example.com/post".into(),
        title: Some("Başlık".into()),
        ..LinkPreview::default()
    });
    // (ad, gönderi, fx, vx, beklenen kök metni, beklenen alıntı metni)
    type ExpectedTranslation = (&'static str, Option<&'static str>);
    type TranslationCase = (
        &'static str,
        BuiltinPost,
        TimedReply,
        TimedReply,
        Option<ExpectedTranslation>,
    );
    let cases: Vec<TranslationCase> = vec![
        (
            "fx çevirisiz, vx tamamlar",
            post("ja", "こんにちは"),
            (0, Ok(post("ja", "こんにちは"))),
            (20, Ok(translated("ja", "Merhaba"))),
            Some(("Merhaba", None)),
        ),
        (
            "ilk çeviri yeter",
            post("de", "Tag"),
            (20, Ok(translated("de", "Gün"))),
            (5_000, Err("yavaş".into())),
            Some(("Gün", None)),
        ),
        (
            "alıntı çevrilir",
            with_quote.clone(),
            (0, Err("fx".into())),
            (0, Ok(quote_done)),
            Some(("English", Some("Harika"))),
        ),
        (
            "ikisi de hata",
            with_quote,
            (0, Err("fx".into())),
            (0, Err("vx".into())),
            None,
        ),
        (
            "link kesik kalır",
            linked,
            (0, Err("fx".into())),
            (
                0,
                Ok(translated("ja", "Bu makale https://example.com/post")),
            ),
            Some(("Bu makale", None)),
        ),
    ];
    for (name, original, fx_reply, vx_reply, want) in cases {
        let started = tokio::time::Instant::now();
        let result = resolve_late_translation(
            &original,
            &engine(),
            after(fx_reply.0, fx_reply.1),
            after(vx_reply.0, vx_reply.1),
        )
        .await;
        assert!(started.elapsed() < Duration::from_secs(1), "{name}");
        let got = result.as_ref().map(|p| {
            (
                p.text.as_str(),
                p.quote
                    .as_deref()
                    .map(|q| q.text.as_str())
                    .filter(|_| p.quote.as_ref().is_some_and(|q| q.translation.is_some())),
            )
        });
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn vx_gaps_are_filled_from_fx_without_rewriting_equal_text() {
    let mut card = post("en", "Uzun bir gönderinin başı…");
    card.stats.views = None;
    assert!(
        needs_enrichment(&card, &engine()),
        "Vx kartı Fx ile tamamlanır"
    );
    let mut full = post("en", "Uzun bir gönderinin başı ve devamı burada");
    full.stats.views = Some(42);
    full.community_note = Some("not".into());
    fill_gaps(&mut card, &full);
    assert_eq!(card.text, "Uzun bir gönderinin başı ve devamı burada");
    assert_eq!(
        (card.stats.views, card.community_note.as_deref()),
        (Some(42), Some("not"))
    );

    // Kesik değil, yalnızca biçim farkı: metin değişmez (kart boşuna düzenlenmez).
    let mut card = post("en", "Aynı metin &amp;");
    card.stats.views = None;
    fill_gaps(&mut card, &post("en", "Aynı metin & ve fazlası"));
    assert_eq!(card.text, "Aynı metin &amp;");
    assert_eq!(card.stats.views, Some(1));
}

#[test]
fn enrichment_and_thread_rules() {
    let mut post = post("en", "1/ demo");
    assert!(!looks_like_thread(&post));
    post.reply_to = reply_parent(Some("KULLANICI"), Some("1"));
    assert!(
        looks_like_thread(&post),
        "kendi tweet'ine yanıt iplik sayılır"
    );
    assert!(
        needs_enrichment(&post, &engine()),
        "metinsiz üst gönderi tamamlanır"
    );
    post.reply_to.as_mut().unwrap().text = "üst".into();
    assert!(!needs_enrichment(&post, &engine()));
    post.language = Some("ja".into());
    assert!(
        needs_enrichment(&post, &engine()),
        "eksik çeviri tamamlanır"
    );
    let off = EngineSettings {
        auto_translate: false,
        ..engine()
    };
    assert!(!needs_enrichment(&post, &off));
    post.reply_to = reply_parent(Some("baskasi"), Some("1"));
    assert!(!looks_like_thread(&post));

    assert_eq!(
        position_in(["1", "2", "3", "4"].into_iter(), "2"),
        Some((2, 4))
    );
    assert_eq!(position_in(["1"].into_iter(), "1"), None);
    assert_eq!(position_in(["1", "2"].into_iter(), "9"), None);
}

#[test]
fn link_helpers() {
    let url = "https://a.com/x";
    for (text, want) in [
        ("haber https://a.com/x", Some("haber")),
        ("haber https://a.com/x. ", Some("haber")),
        ("https://a.com/x", Some("")),
        ("bak https://a.com/x sonra", None),
        ("bak https://b.com/r?u=https://a.com/x", None),
    ] {
        assert_eq!(strip_trailing_link(text, url).as_deref(), want, "{text}");
    }
    for (text, want) in [
        (
            "t https://t.co/a https://x.com/b/status/9 https://example.com/h?x=1.",
            Some("https://example.com/h?x=1"),
        ),
        (
            "bak https://mobile.twitter.com/b/status/9 https://pbs.twimg.com/a.jpg",
            None,
        ),
        ("https://notx.com/haber", Some("https://notx.com/haber")),
        ("link yok", None),
    ] {
        assert_eq!(external_link(text).as_deref(), want, "{text}");
    }
    assert_eq!(
        host_label("https://www.bbc.com.tr:8443/h").as_deref(),
        Some("bbc.com.tr")
    );
    assert!(host_label("https://x.com/b").is_none());

    let page = url::Url::parse("https://example.com/haber/1").unwrap();
    let long = format!("https://cdn.example.com/{}.png", "a".repeat(600));
    for (raw, want) in [
        ("/x.png", Some("https://example.com/x.png".to_string())),
        (
            "//cdn.example.com/x.png",
            Some("https://cdn.example.com/x.png".to_string()),
        ),
        ("javascript:alert(1)", None),
        (long.as_str(), Some(long.clone())),
        (&format!("https://c.com/{}", "a".repeat(2100)), None),
    ] {
        assert_eq!(link_preview_image(&page, raw), want);
    }
}

#[test]
fn link_preview_metadata_cannot_inject_masked_links() {
    let html = r#"<meta property="og:title" content="Başlık @everyone">
        <meta property="og:description" content="[Claim](https://phish)">
        <meta property="og:site_name" content="[Site](https://phish)">"#;
    let preview = build_link_preview("https://example.com/a_(b)[c]", html).unwrap();
    assert_eq!(preview.url, "https://example.com/a_%28b%29%5Bc%5D");
    assert_eq!(
        preview.description.as_deref(),
        Some("\\[Claim\\](https://phish)")
    );
    assert_eq!(
        preview.site_name.as_deref(),
        Some("\\[Site\\](https://phish)")
    );
    assert_eq!(preview.title.as_deref(), Some("Başlık @\u{200b}everyone"));
}

#[test]
fn urls_and_ids() {
    for (handle, id, want) in [
        (Some("biri_1"), "42", Some("https://x.com/biri_1/status/42")),
        (Some("kötü/../ad"), "42", Some("https://x.com/i/status/42")),
        (None, "42", Some("https://x.com/i/status/42")),
        (Some("biri"), "42?x=1", None),
        (Some("biri"), "", None),
    ] {
        assert_eq!(status_url(handle, id).as_deref(), want);
    }
    assert_eq!(
        find_tweet_url(
            "[Alıntılanan](https://x.com/q/status/1) [Link](https://fxtwitter.com/a/status/2)"
        )
        .as_deref(),
        Some("https://x.com/a/status/2")
    );
    assert_eq!(
        find_tweet_url("bak https://vxtwitter.com/a/status/3").as_deref(),
        Some("https://x.com/a/status/3")
    );
    assert_eq!(duration_secs(13_650), 14);
}

#[test]
fn gif_command_picks_the_source_quality_variant() {
    let tweet: FxTweet = serde_json::from_value(json!({
        "media": { "videos": [{
            "type": "video",
            "url": "https://video.twimg.com/v/low.mp4",
            "duration": 8.5,
            "formats": [
                { "url": "https://video.twimg.com/v/480.mp4", "container": "mp4", "bitrate": 950000 },
                { "url": "https://video.twimg.com/v/1080.mp4", "container": "mp4", "bitrate": 10368000 },
                { "url": "https://video.twimg.com/v/pl.m3u8", "container": "m3u8" }
            ]
        }]},
    }))
    .unwrap();
    assert_eq!(
        gif_sources(&tweet),
        vec![("https://video.twimg.com/v/1080.mp4".to_string(), Some(8.5))]
    );
}

#[tokio::test]
#[ignore = "requires live FxTwitter/vxTwitter access; run explicitly"]
async fn live_fetch_main_and_alternative_sources() {
    let client = reqwest::Client::builder()
        .tls_backend_rustls()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let parsed = ParsedPost {
        platform: Platform::Twitter,
        original_url: "https://x.com/firstshowing/status/2106814102412968268".to_string(),
        is_spoiler: false,
        user_comment: None,
    };
    for alternative in [false, true] {
        let engine = EngineSettings {
            x_alternative_source: alternative,
            ..EngineSettings::default()
        };
        let fetched = fetch(&client, &parsed, &engine).await.unwrap();
        assert_eq!(fetched.post.quote.unwrap().author.handle, "Mark_Hobin");
        assert_eq!(
            fetched.post.stats.views.is_some(),
            !alternative,
            "vx görüntülenme vermez"
        );
    }
}

#[test]
fn reply_hides_the_leading_mentions_like_x() {
    let reply = |text: &str| {
        let mut post = fx(&json!({
            "url": "https://x.com/StadiaTime/status/2",
            "text": text,
            "author": { "screen_name": "StadiaTime" },
            "replying_to": "BNGServerStatus", "replying_to_status": "1",
        }));
        hide_reply_mentions(&mut post);
        post.text
    };
    assert_eq!(
        reply("@BNGServerStatus @Bungie If we can't play, we'll do it ourselves!"),
        "If we can't play, we'll do it ourselves!"
    );
    assert_eq!(
        reply("@Bungie's servers are down"),
        "@Bungie's servers are down"
    );
    assert_eq!(
        reply("@BNGServerStatus"),
        "@BNGServerStatus",
        "yalnızca bahsetme kalır"
    );

    let mut standalone = fx(&json!({
        "url": "https://x.com/a/status/3",
        "text": "@Bungie fix it",
        "author": { "screen_name": "a" },
        "quote": {
            "url": "https://x.com/b/status/4",
            "text": "@elonmusk you're wrong",
            "author": { "screen_name": "b" },
            "replying_to": "elonmusk", "replying_to_status": "5",
        },
    }));
    hide_reply_mentions(&mut standalone);
    assert_eq!(
        standalone.text, "@Bungie fix it",
        "yanıt değilse dokunulmaz"
    );
    assert_eq!(
        standalone.quote.unwrap().text,
        "@elonmusk you're wrong",
        "alıntıda Yanıtlanan satırı yok: kime yazıldığı metinde kalır"
    );
}

#[test]
fn late_vx_translation_keeps_reply_mentions_hidden() {
    let mut target = post("en", "If we can't play");
    target.reply_to = reply_parent(Some("BNGServerStatus"), Some("1"));
    let candidate = translated("en", "@BNGServerStatus Oynayamıyorsak kendimiz yaparız");
    apply_translation_from(&mut target, &candidate, &engine());
    assert_eq!(target.text, "Oynayamıyorsak kendimiz yaparız");
}

#[test]
fn unconvertible_video_falls_through_to_the_quote() {
    let tweet: FxTweet = serde_json::from_value(json!({
        "media": { "videos": [{ "type": "video", "url": "https://v/x.m3u8" }] },
    }))
    .unwrap();
    assert!(gif_sources(&tweet).is_empty());
}

#[test]
fn gif_sources_over_ten_seconds_are_rejected() {
    let videos = vec![
        ("https://video.twimg.com/a.mp4".to_string(), Some(10.0)),
        ("https://video.twimg.com/b.mp4".to_string(), Some(10.5)),
        ("https://video.twimg.com/c.mp4".to_string(), None),
    ];
    assert_eq!(
        short_enough(videos),
        vec![
            "https://video.twimg.com/a.mp4",
            "https://video.twimg.com/c.mp4"
        ]
    );
}
