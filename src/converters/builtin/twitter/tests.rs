use super::*;
use serde_json::json;

fn engine() -> EngineSettings {
    EngineSettings {
        auto_translate: true,
        show_quote: true,
        translation_target: "tr".into(),
        ..EngineSettings::default()
    }
}

fn fx(json: &serde_json::Value) -> BuiltinPost {
    let tweet: FxTweet = serde_json::from_value(json.clone()).unwrap();
    fx_to_post(&tweet, "https://x.com/user/status/1", &engine())
}

fn vx(json: &serde_json::Value) -> BuiltinPost {
    let tweet: VxTweet = serde_json::from_value(json.clone()).unwrap();
    vx_to_post(&tweet, "https://x.com/user/status/1")
}

fn post(lang: &str, text: &str) -> BuiltinPost {
    let mut post = BuiltinPost::new(
        Platform::Twitter,
        "https://x.com/user/status/1",
        Author::new("User", "user"),
    );
    post.language = Some(lang.to_string());
    post.text = text.to_string();
    // Like Fx data: has views, no Vx gaps.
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
fn thread_ids_reject_duplicates_and_missing_anchor() {
    let ok = vec!["1".into(), "2".into(), "3".into()];
    assert!(valid_thread_ids(&ok, "2"));
    assert!(!valid_thread_ids(&ok, "9"));
    let dup = vec!["1".into(), "2".into(), "1".into()];
    assert!(!valid_thread_ids(&dup, "2"));
}

#[test]
fn poll_counts_and_malformed_options_are_isolated() {
    let mut raw = serde_json::json!({"poll":{"choices":[{"label":"A","count":3},{"label":"B","count":1}],"ends_at":"2025-01-01T00:00:00Z"}});
    let poll = fx(&raw).x.poll.unwrap();
    assert_eq!(poll.total, 4);
    assert_eq!(poll.ends, Some(1735689600));
    raw["poll"]["choices"][0]["count"] = serde_json::json!(-1);
    assert!(fx(&raw).x.poll.is_none());
}

#[test]
fn fx_payload_maps_every_field() {
    let post = fx(&json!({
        "url": "https://twitter.com/user/status/1",
        "text": "Hello https://t.co/media",
        "lang": "en",
        "created_timestamp": 1_714_998_896,
        "author": { "name": " ", "screen_name": "user", "verification": { "verified": true } },
        "bookmarks": 123, "likes": 1, "retweets": 2, "replies": 3, "quotes": 4, "views": 5,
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
    assert_eq!(post.url, "https://x.com/user/status/1");
    assert_eq!(post.text, "Hello");
    assert_eq!(post.x.bookmarks, Some(123));
    assert_eq!(
        post.author.name, "user",
        "an empty name falls back to the username"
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

/// Grok returning the text untranslated does not count as a translation (the card would be edited
/// for nothing).
#[test]
fn untranslated_grok_text_is_not_a_translation() {
    let quoted = fx(&json!({
        "text": "", "lang": "zxx",
        "quote": { "id": "9", "author": { "screen_name": "q" }, "text": "Pas banget", "lang": "in",
                   "translation": { "text": "Pas banget", "source_lang": "in", "provider": "grok" } }
    }));
    assert!(quoted.quote.unwrap().translation.is_none());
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
        "qrt": { "text": "quote", "user_screen_name": "q", "qrt": null }
    }));
    assert_eq!(post.url, "https://x.com/ad/status/1");
    assert_eq!(post.text, "a & b", "the Vx translation is not read");
    assert!(post.translation.is_none());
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
    assert_eq!(post.quote.unwrap().text, "quote");

    let retweet = vx(
        &json!({ "text": "", "retweet": { "text": "inner", "user_screen_name": "a", "qrt": { "text": "q" } } }),
    );
    assert_eq!(retweet.text, "inner");
    assert!(
        retweet.quote.is_none(),
        "the quote chain inside a retweet is not shown"
    );
}

#[test]
fn vx_payload_rewrites_twitter_com_urls_to_x_com() {
    let post = vx(&json!({
        "tweetID": "1",
        "tweetURL": "https://twitter.com/ad/status/1",
        "text": "hello",
        "user_screen_name": "ad",
        "qrt": {
            "tweetID": "2",
            "tweetURL": "https://mobile.twitter.com/q/status/2",
            "text": "quote",
            "user_screen_name": "q"
        }
    }));
    assert_eq!(post.url, "https://x.com/ad/status/1");
    assert_eq!(post.quote.unwrap().url, "https://x.com/q/status/2");
    assert_eq!(
        canonical_x_url("https://www.twitter.com/u/status/3"),
        "https://x.com/u/status/3"
    );
    assert_eq!(
        canonical_x_url("https://x.com/u/status/4"),
        "https://x.com/u/status/4"
    );
}

#[tokio::test(start_paused = true)]
async fn first_data_prefers_fx_briefly_then_takes_the_fastest() {
    let ok = |text: &str| Ok(post("en", text));
    let err = |msg: &str| Err(msg.to_string());
    // (name, main, fallback, expected text and whether it came from the fallback); `None`: both
    // fail
    type Case = (
        &'static str,
        TimedReply,
        TimedReply,
        Option<(&'static str, bool)>,
    );
    let cases: Vec<Case> = vec![
        (
            "main fails",
            (5, err("fx 500")),
            (5, ok("vx")),
            Some(("vx", true)),
        ),
        (
            "main is slow",
            (3_000, ok("fx")),
            (10, ok("vx")),
            Some(("vx", true)),
        ),
        (
            "main within patience",
            (60, ok("fx")),
            (5, ok("vx")),
            Some(("fx", false)),
        ),
        (
            "fallback after patience",
            (3_000, ok("fx")),
            (300, ok("vx")),
            Some(("vx", true)),
        ),
        (
            "fallback fails, main arrives",
            (150, ok("fx")),
            (5, err("vx")),
            Some(("fx", false)),
        ),
        ("all fail", (5, err("fx 500")), (5, err("vx 404")), None),
    ];
    for (name, primary, fallback, want) in cases {
        let started = tokio::time::Instant::now();
        let result = first_data(after(primary.0, primary.1), after(fallback.0, fallback.1)).await;
        let fallback_at = Duration::from_millis(fallback.0);
        assert!(
            started.elapsed() <= PRIMARY_PATIENCE.max(fallback_at),
            "{name}: the card must not be delayed ({:?})",
            started.elapsed()
        );
        match (want, result) {
            (Some(want), Ok((post, from_fallback))) => {
                assert_eq!((post.text.as_str(), from_fallback), want, "{name}");
            }
            (None, Err(error)) => assert!(
                error.contains("fx 500") && error.contains("vx 404"),
                "{name}"
            ),
            (_, other) => panic!("{name}: {:?}", other.map(|(p, _)| p.text)),
        }
    }
}

#[test]
fn fx_reply_is_shared_whatever_link_the_card_carries() {
    // A Vx card carries `twitter.com/…` and the user `x.com/…`: both must wait for the same Fx
    // response. The key therefore takes no link; only what must differ is checked here.
    assert_ne!(
        fx_key("42", Some("tr")),
        fx_key("42", None),
        "the response with a language suffix is separate"
    );
    assert_ne!(fx_key("42", None), fx_key("43", None));
}

#[test]
fn one_fx_reply_completes_translation_and_gaps() {
    let mut with_quote = post("en", "English");
    with_quote.quote = Some(Box::new(post("ja", "すごい")));
    let mut quote_done = with_quote.clone();
    quote_done.quote = Some(Box::new(translated("ja", "Great")));
    let mut linked = post("ja", "この記事");
    linked.link_preview = Some(LinkPreview {
        url: "https://example.com/post".into(),
        title: Some("Title".into()),
        ..LinkPreview::default()
    });
    // (name, card, Fx response, expected root text, expected quote translation)
    type Case = (
        &'static str,
        BuiltinPost,
        BuiltinPost,
        &'static str,
        Option<&'static str>,
    );
    let cases: Vec<Case> = vec![
        (
            "the root is translated",
            post("de", "Tag"),
            translated("de", "Gün"),
            "Gün",
            None,
        ),
        (
            "Fx has no translation: unchanged",
            post("ja", "こんにちは"),
            post("ja", "こんにちは"),
            "こんにちは",
            None,
        ),
        (
            "the quote is translated",
            with_quote,
            quote_done,
            "English",
            Some("Great"),
        ),
        (
            "the link stays cut off",
            linked,
            translated("ja", "This article https://example.com/post"),
            "This article",
            None,
        ),
    ];
    for (name, mut card, full, text, quote) in cases {
        complete_from_fx(&mut card, &full, &engine());
        let quote_text = card
            .quote
            .as_deref()
            .filter(|quote| quote.translation.is_some())
            .map(|quote| quote.text.as_str());
        assert_eq!((card.text.as_str(), quote_text), (text, quote), "{name}");
    }
}

#[test]
fn vx_gaps_are_filled_from_fx_without_rewriting_equal_text() {
    let mut card = post("en", "The start of a long post…");
    card.stats.views = None;
    assert!(
        needs_enrichment(&card, &engine()),
        "a Vx card is completed with Fx"
    );
    let mut full = post("en", "The start of a long post and the rest here");
    full.stats.views = Some(42);
    full.community_note = Some("not".into());
    fill_gaps(&mut card, &full);
    assert_eq!(card.text, "The start of a long post and the rest here");
    assert_eq!(
        (card.stats.views, card.community_note.as_deref()),
        (Some(42), Some("not"))
    );

    // Not cut off, only a formatting difference: the text stays (the card is not edited for
    // nothing).
    let mut card = post("en", "Same text &amp;");
    card.stats.views = None;
    fill_gaps(&mut card, &post("en", "Same text & more"));
    assert_eq!(card.text, "Same text &amp;");
    assert_eq!(card.stats.views, Some(1));
}

#[test]
fn endlessly_repeated_letter_is_not_a_translation() {
    let mut card = post("pt", "isso me faz lembrar");
    let broken = format!("sikti{}", "r".repeat(300));
    apply_translation(&mut card, Some(&broken), None, &engine());
    assert_eq!(card.text, "isso me faz lembrar");
    assert!(card.translation.is_none());

    // The post itself has the long run.
    let mut card = post("pt", &"k".repeat(60));
    let laugh = format!("{} haha", "k".repeat(60));
    apply_translation(&mut card, Some(&laugh), None, &engine());
    assert_eq!(card.text, laugh);
}

#[test]
fn x_completes_the_vx_card_so_that_no_edit_follows() {
    let mut card = post("en", "Text\n\n(Source:");
    card.stats.views = None;
    card.quote = Some(Box::new(post("ja", "Cut")));
    let mut full = post("en", "Text\n\n(Source: https://example.com/a)");
    full.author.verified = true;
    let mut quote = translated("ja", "Çeviri");
    quote.author.verified = true;
    full.quote = Some(Box::new(quote));

    complete_from_x(&mut card, &full, &engine());
    assert_eq!(card.text, full.text);
    assert!(card.author.verified);
    let quote = card.quote.as_deref().unwrap();
    assert_eq!(
        (quote.text.as_str(), quote.author.verified),
        ("Çeviri", true)
    );
    // Neither a gap nor a missing translation is left; a link preview is only for posts without
    // media or quote.
    assert!(!needs_enrichment(&card, &engine()));
}

#[test]
fn vx_and_x_preserve_reply_target_and_hide_leading_mentions() {
    let vx: VxTweet = serde_json::from_value(json!({
        "tweetID": "50",
        "text": "@parent Hello",
        "user_screen_name": "child",
        "replyingTo": "parent",
        "replyingToID": "10"
    }))
    .unwrap();
    let mut from_vx = vx_to_post(&vx, "https://x.com/child/status/50");
    hide_reply_mentions(&mut from_vx);
    assert_eq!(from_vx.text, "Hello");
    assert_eq!(
        from_vx.reply_to.as_deref().map(|p| p.url.as_str()),
        Some("https://x.com/parent/status/10")
    );

    // When Vx lacks reply fields, X's own data fills `reply_to` before sending, hides the leading
    // mention and leaves parent text enrichment enabled.
    let mut card = post("en", "@parent Hello");
    card.stats.views = None;
    let mut full = post("en", "@parent Hello");
    full.reply_to = reply_parent(Some("parent"), Some("10"));
    complete_from_x(&mut card, &full, &engine());
    assert_eq!(card.text, "Hello");
    assert_eq!(
        card.reply_to.as_deref().map(|p| p.url.as_str()),
        Some("https://x.com/parent/status/10")
    );
    assert!(needs_enrichment(&card, &engine()));

    // Late Fx completion restores cut-off long reply text even when Fx already stripped the
    // leading `@user` mention that plain Vx kept.
    let mut cut_vx = post("en", "@parent The start of a long reply…");
    cut_vx.stats.views = None;
    let mut late_fx = post("en", "The start of a long reply and the rest of it");
    late_fx.reply_to = reply_parent(Some("parent"), Some("10"));
    complete_from_fx(&mut cut_vx, &late_fx, &engine());
    assert_eq!(cut_vx.text, "The start of a long reply and the rest of it");
    assert_eq!(
        cut_vx.reply_to.as_deref().map(|p| p.url.as_str()),
        Some("https://x.com/parent/status/10")
    );
}

#[test]
fn enrichment_and_thread_rules() {
    let mut post = post("en", "1/ demo");
    assert!(!looks_like_thread(&post));
    post.reply_to = reply_parent(Some("USER"), Some("1"));
    assert!(
        looks_like_thread(&post),
        "a reply to one's own tweet counts as a thread"
    );
    assert!(
        needs_enrichment(&post, &engine()),
        "a parent post without text is completed"
    );
    post.reply_to.as_mut().unwrap().text = "parent".into();
    assert!(!needs_enrichment(&post, &engine()));
    post.reply_to.as_mut().unwrap().language = Some("pt".into());
    assert!(
        needs_enrichment(&post, &engine()),
        "an untranslated parent post is translated during enrichment"
    );
    let mut translated_parent = post.reply_to.as_deref().unwrap().clone();
    translated_parent.text = "çevrilmiş üst gönderi".into();
    translated_parent.translation = Some(Translation {
        source: Some("pt".into()),
    });
    apply_parent(&mut post, translated_parent, &engine());
    assert_eq!(
        post.reply_to.as_deref().unwrap().text,
        "çevrilmiş üst gönderi"
    );
    assert!(!needs_enrichment(&post, &engine()));
    post.language = Some("ja".into());
    assert!(
        needs_enrichment(&post, &engine()),
        "a missing translation is completed"
    );
    let off = EngineSettings {
        auto_translate: false,
        ..engine()
    };
    assert!(!needs_enrichment(&post, &off));
    post.reply_to = reply_parent(Some("stranger"), Some("1"));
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
        ("see https://a.com/x later", None),
        ("see https://b.com/r?u=https://a.com/x", None),
    ] {
        assert_eq!(strip_trailing_link(text, url).as_deref(), want, "{text}");
    }
    for (text, want) in [
        (
            "t https://t.co/a https://x.com/b/status/9 https://example.com/h?x=1.",
            Some("https://example.com/h?x=1"),
        ),
        (
            "see https://mobile.twitter.com/b/status/9 https://pbs.twimg.com/a.jpg",
            None,
        ),
        ("https://notx.com/haber", Some("https://notx.com/haber")),
        ("no link", None),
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
    let html = r#"<meta property="og:title" content="Title @everyone">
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
    assert_eq!(preview.title.as_deref(), Some("Title @\u{200b}everyone"));
}

#[test]
fn urls_and_ids() {
    for (handle, id, want) in [
        (Some("biri_1"), "42", Some("https://x.com/biri_1/status/42")),
        (Some("bád/../ad"), "42", Some("https://x.com/i/status/42")),
        (None, "42", Some("https://x.com/i/status/42")),
        (Some("someone"), "42?x=1", None),
        (Some("someone"), "", None),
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
        find_tweet_url("see https://vxtwitter.com/a/status/3").as_deref(),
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
        let fetched = fetch(&client, &parsed, &engine, None).await.unwrap();
        assert_eq!(fetched.post.quote.unwrap().author.handle, "Mark_Hobin");
    }
    // Whichever source carried the card, the single shared Fx response has the view count.
    let engine = EngineSettings::default();
    let req = Request {
        client: &client,
        url: &parsed.original_url,
        id: "2106814102412968268",
        engine: &engine,
        x_auth_token: None,
    };
    assert!(fx_once(&req).await.unwrap().stats.views.is_some());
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
        "only the mention remains"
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
        "not a reply, so nothing changes"
    );
    assert_eq!(
        standalone.quote.unwrap().text,
        "@elonmusk you're wrong",
        "a quote has no Yanıtlanan line: the text keeps who it was written to"
    );
}

#[test]
fn late_vx_translation_keeps_reply_mentions_hidden() {
    let mut target = post("en", "If we can't play");
    target.reply_to = reply_parent(Some("BNGServerStatus"), Some("1"));
    let candidate = translated("en", "@BNGServerStatus If we cannot play it we build it");
    apply_translation_from(&mut target, &candidate, &engine());
    assert_eq!(target.text, "If we cannot play it we build it");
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

#[test]
fn stored_verified_marks_reach_the_post_and_its_quote() {
    let mut card = post("en", "text");
    let mut quote = post("en", "quote");
    quote.author.handle = "Other".into();
    card.quote = Some(Box::new(quote));
    assert_eq!(
        badges(&card),
        [("user".to_string(), false), ("other".to_string(), false)]
    );
    mark_verified(&mut card, &["other".to_string()]);
    assert!(!card.author.verified);
    assert!(card.quote.as_deref().unwrap().author.verified);

    // The late Fx response fills the mark in, so an edit for another reason shows it.
    let mut full = post("en", "text");
    full.author.verified = true;
    fill_gaps(&mut card, &full);
    assert!(card.author.verified);
}
