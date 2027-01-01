use super::*;
use crate::settings::EngineSettings;
use serde_json::json;

fn parse(tweet: &serde_json::Value) -> Option<BuiltinPost> {
    let body = json!({ "data": { "tweetResult": { "result": tweet } } });
    let response: Response = serde_json::from_value(body).unwrap();
    to_post(response.data.tweet_result.result.unwrap().unwrap())
}

fn user(handle: &str, verified: bool) -> serde_json::Value {
    json!({ "user_results": { "result": {
        "core": { "screen_name": handle }, "is_blue_verified": verified,
        "verification": { "verified": false }
    } } })
}

#[test]
fn long_post_keeps_its_late_link_and_the_quote_is_complete() {
    let tweet = json!({
        "__typename": "Tweet",
        "rest_id": "1",
        "core": user("Film", true),
        "legacy": {
            "full_text": "Halle &amp; Famke…", "lang": "en", "entities": {},
            "bookmark_count": 24, "quote_count": 3,
            "quoted_status_permalink": { "url": "https://t.co/quote" }
        },
        "note_tweet": { "note_tweet_results": { "result": {
            "text": "Halle & Famke\n\n(Source: https://t.co/late) https://t.co/quote",
            "entity_set": { "urls": [
                { "url": "https://t.co/late", "expanded_url": "https://example.com/a" }
            ] }
        } } },
        "views": { "count": "533047" },
        "birdwatch_pivot": { "subtitle": { "text": "Context" } },
        // Limited replies: the quote is one level deeper.
        "quoted_status_result": { "result": { "tweet": {
            "rest_id": "2", "core": user("other", false),
            "legacy": { "full_text": "Quoted https://t.co/media", "lang": "ja" }
        } } }
    });
    let post = parse(&tweet).unwrap();
    assert_eq!(
        post.text,
        "Halle & Famke\n\n(Source: https://example.com/a)"
    );
    assert_eq!(post.url, "https://x.com/Film/status/1");
    assert!(post.author.verified);
    assert_eq!(post.stats.views, Some(533_047));
    assert_eq!(post.stats.quotes, 3);
    assert_eq!(post.x.bookmarks, Some(24));
    assert_eq!(post.community_note.as_deref(), Some("Context"));
    let quote = post.quote.unwrap();
    assert_eq!(
        (quote.text.as_str(), quote.author.verified),
        ("Quoted", false)
    );
    assert_eq!(quote.url, "https://x.com/other/status/2");
}

#[test]
fn retweet_is_the_original_and_a_hidden_post_is_nothing() {
    let retweet = json!({
        "rest_id": "3", "core": user("fan", false),
        "legacy": { "full_text": "RT @film: Text", "retweeted_status_result": { "result": {
            "rest_id": "1", "core": user("film", true), "legacy": { "full_text": "Text" }
        } } }
    });
    let post = parse(&retweet).unwrap();
    assert_eq!((post.text.as_str(), post.author.verified), ("Text", true));

    let hidden = json!({ "__typename": "TweetTombstone" });
    assert!(parse(&hidden).is_none());
    let deleted: Response = serde_json::from_str(r#"{"data":{"tweetResult":{}}}"#).unwrap();
    assert!(deleted.data.tweet_result.result.is_none());
}

#[test]
fn reply_target_author_name_and_media_are_parsed_from_x() {
    let tweet = json!({
        "rest_id": "42",
        "core": { "user_results": { "result": {
            "core": { "name": "Parent Display", "screen_name": "parent_user" },
            "is_blue_verified": false,
            "verification": { "verified": false }
        } } },
        "legacy": {
            "full_text": "@other reply text https://t.co/pic",
            "lang": "en",
            "possibly_sensitive": true,
            "in_reply_to_screen_name": "other",
            "in_reply_to_status_id_str": "10",
            "extended_entities": { "media": [
                { "media_url_https": "https://pbs.twimg.com/media/a.jpg", "type": "photo" },
                { "media_url_https": "https://pbs.twimg.com/amplify_video_thumb/v.jpg", "type": "video" }
            ] }
        }
    });
    let post = parse(&tweet).unwrap();
    assert_eq!(post.author.name, "Parent Display");
    assert_eq!(post.author.handle, "parent_user");
    assert!(post.sensitive);
    let reply = post.reply_to.expect("reply target");
    assert_eq!(reply.author.handle, "other");
    assert_eq!(reply.url, "https://x.com/other/status/10");
    assert_eq!(post.media.len(), 2);
    assert_eq!(post.media[0].kind, MediaKind::Image);
    assert_eq!(post.media[0].poster, None);
    assert_eq!(post.media[1].kind, MediaKind::Video);
    assert_eq!(
        post.media[1].poster.as_deref(),
        Some("https://pbs.twimg.com/amplify_video_thumb/v.jpg")
    );
}

#[test]
fn ready_translation_is_read_and_a_missing_one_is_not_an_error() {
    let body = |grok: serde_json::Value| {
        json!({ "data": { "tweetResult": { "result": {
            "rest_id": "1", "grok_translated_post_with_availability": grok
        } } } })
        .to_string()
    };
    let ready = json!({ "is_available": true, "data": {
        "translation": "Merhaba", "source_language": "es", "entities": { "urls": [] }
    } });
    let found = parse_tweet(&body(ready)).unwrap().grok.data.unwrap();
    assert_eq!(found.translation, "Merhaba");
    assert_eq!(found.source_language.as_deref(), Some("es"));
    let missing = body(json!({ "is_available": false }));
    assert!(parse_tweet(&missing).unwrap().grok.data.is_none());
}

#[tokio::test]
#[ignore = "requires live X access; run explicitly"]
async fn live_post_and_translation() {
    let login = std::env::var("X_AUTH_TOKEN").expect("live test requires X_AUTH_TOKEN");
    let client = reqwest::Client::new();
    // (post, target, does X have it ready): English and Turkish posts are left to Fx.
    for (id, target, ready) in [
        ("2135783173686522117", "tr", true),
        ("2133180243007750214", "tr", true),
        ("2135329766949675294", "en", true),
        ("2135792540523565422", "tr", false),
        ("2135775005522690289", "en", false),
    ] {
        let engine = EngineSettings {
            auto_translate: true,
            show_quote: true,
            translation_target: target.into(),
            translation_skip: Vec::new(),
            ..EngineSettings::default()
        };
        let url = format!("https://x.com/i/status/{id}");
        let request = super::super::Request {
            client: &client,
            url: &url,
            id,
            engine: &engine,
            x_auth_token: Some(&login),
        };
        let started = Instant::now();
        let post = fetch(&request).await.expect("X data");
        eprintln!(
            "{id} {:?} verified={} views={:?} note={:?} quote={:?} translation={:?}\n{}\n",
            started.elapsed(),
            post.author.verified,
            post.stats.views,
            post.community_note,
            post.quote.as_ref().map(|quote| quote.author.verified),
            post.translation,
            post.text
        );
        assert!(post.stats.views.is_some());
        assert_eq!(post.translation.is_some(), ready, "{id}");
        assert!(!post.text.ends_with("(Source:"));
    }
}
