//! Property-based tests turning past bug fixes and implicit invariants into executable checks.

use proptest::prelude::*;
use serenity::all::{ChannelId, GuildId, RoleId};

use crate::converters::builtin::opengraph::parse_open_graph;
use crate::converters::builtin::render::{
    RenderOptions, ResolvedMedia, VisibilityDecision, escape_markdown, format_count,
};
use crate::converters::builtin::v2::{V2Card, build_payload};
use crate::converters::builtin::{
    Author, BuiltinPost, CustomCard, LinkPreview, Media, MediaKind, parse_timestamp,
    sanitize_webhook_name, strip_trailing_media_links, unescape_html,
};
use crate::converters::parser::{Platform, letterboxd_profile_user, parse_message, shared_links};
use crate::settings::{
    AppSettings, EmojiSettings, EngineSettings, FilterMode, GuildOverride, Module, Overrides,
    PlatformModules, RoleFilterSettings, SensitiveMode,
};
use crate::telemetry::HttpHost;
use crate::utils::{base64_encode, secret_matches, truncate_chars};

fn arb_id() -> impl Strategy<Value = String> {
    "[0-9]{5,18}"
}

fn arb_slug() -> impl Strategy<Value = String> {
    "[a-z0-9]{2,12}(-[a-z0-9]{1,8}){0,3}"
}

fn arb_user() -> impl Strategy<Value = String> {
    "[a-zA-Z][a-zA-Z0-9_]{1,15}"
}

fn arb_supported_url() -> impl Strategy<Value = (Platform, String)> {
    prop_oneof![
        (arb_user(), arb_id())
            .prop_map(|(u, id)| (Platform::Twitter, format!("https://x.com/{u}/status/{id}"))),
        (arb_user(), arb_id()).prop_map(|(u, id)| (
            Platform::TikTok,
            format!("https://www.tiktok.com/@{u}/video/{id}")
        )),
        "[a-zA-Z0-9_-]{8,14}".prop_map(|id| (
            Platform::Instagram,
            format!("https://www.instagram.com/reel/{id}")
        )),
        (arb_user(), "[a-z0-9]{6,8}").prop_map(|(sub, id)| (
            Platform::Reddit,
            format!("https://www.reddit.com/r/{sub}/comments/{id}")
        )),
        (arb_user(), "[a-z0-9]{10,14}").prop_map(|(h, rkey)| (
            Platform::Bluesky,
            format!("https://bsky.app/profile/{h}.bsky.social/post/{rkey}")
        )),
        "[a-zA-Z0-9]{22}".prop_map(|id| (
            Platform::Spotify,
            format!("https://open.spotify.com/track/{id}")
        )),
        "[A-Za-z0-9_-]{8,20}"
            .prop_map(|slug| (Platform::Twitch, format!("https://clips.twitch.tv/{slug}"))),
        "[A-Z0-9]{26}".prop_map(|id| (
            Platform::Kick,
            format!("https://kick.com/channel/clips/clip_{id}")
        )),
        "[A-Za-z0-9]{10,16}".prop_map(|id| (
            Platform::Xbox,
            format!("https://www.xbox.com/play/media/{id}")
        )),
        "[0-9]{6,10}".prop_map(|id| (
            Platform::Pixiv,
            format!("https://www.pixiv.net/artworks/{id}")
        )),
        // Regression B.4: www.tumblr.com/<blog>/post/<id> must canonicalize cleanly
        (arb_slug(), "[0-9]{8,14}").prop_map(|(blog, id)| (
            Platform::Tumblr,
            format!("https://www.tumblr.com/{blog}/post/{id}")
        )),
        "[A-Za-z0-9_-]{11}".prop_map(|id| (
            Platform::YouTube,
            format!("https://www.youtube.com/post/{id}")
        )),
        arb_slug().prop_map(|slug| (
            Platform::Letterboxd,
            format!("https://letterboxd.com/film/{slug}/")
        )),
        "[A-Z0-9]{10}".prop_map(|asin| (
            Platform::Amazon,
            format!("https://www.amazon.com.tr/dp/{asin}")
        )),
        (arb_slug(), arb_slug(), "[0-9]{6,10}").prop_map(|(b, n, id)| (
            Platform::Trendyol,
            format!("https://www.trendyol.com/{b}/{n}-p-{id}")
        )),
        (arb_slug(), "[A-Z0-9]{8,14}").prop_map(|(n, sku)| (
            Platform::Hepsiburada,
            format!("https://www.hepsiburada.com/{n}-p-{sku}")
        )),
    ]
}

fn make_card<'a>(
    post: &'a BuiltinPost,
    resolved: &'a ResolvedMedia,
    options: &'a RenderOptions,
    emojis: &'a EmojiSettings,
    spoiler: bool,
) -> V2Card<'a> {
    V2Card {
        post,
        options,
        resolved,
        emojis,
        spoiler,
        sender: None,
        user_comment: None,
        impersonation: None,
        allowed_mentions: None,
    }
}

proptest! {
    /// Any mix of marks and links: no panic, at most four cards, each link once, and the words the
    /// user wrote stay on the first card.
    #[test]
    fn shared_links_keep_the_words_and_never_repeat(
        parts in prop::collection::vec(
            prop::sample::select(vec![
                "`", "```", "<", ">", "$", "||", "[", "](", ")", " ", "\n", "çöp", "://",
                "https://x.com/a/status/1", "https://x.com/b/status/2",
                "https://www.reddit.com/r/a/comments/abc/x/", "https://bsky.app/profile/a.b/post/3abc",
            ]),
            0..14,
        )
    ) {
        let text = parts.concat();
        let posts = shared_links(&text, &[]);
        prop_assert!(posts.len() <= 4);
        let mut urls: Vec<_> = posts.iter().map(|post| &post.original_url).collect();
        urls.sort();
        urls.dedup();
        prop_assert_eq!(urls.len(), posts.len());
        if let Some(first) = posts.first() {
            let note = first.user_comment.clone().unwrap_or_default();
            prop_assert!(!note.contains('\u{E000}'), "the internal mark leaked");
            // Glued to a link a word belongs to it, so only free words are counted.
            let words = text.split_whitespace().filter(|word| *word == "çöp").count();
            prop_assert!(note.matches("çöp").count() >= words, "{text:?} -> {note:?}");
        }
    }

    // ── 1. URL Parser & Spoiler Invariants ───────────────────────────────────

    #[test]
    fn parser_never_panics_on_arbitrary_utf8(s in "\\PC{0,256}") {
        let _ = parse_message(&s);
        let _ = letterboxd_profile_user(&s);
    }

    #[test]
    fn parser_canonicalization_is_idempotent_and_markdown_safe((platform, url) in arb_supported_url()) {
        let parsed = parse_message(&url).expect("supported URL must parse");
        prop_assert_eq!(parsed.platform, platform);
        prop_assert!(!parsed.is_spoiler);
        prop_assert_eq!(parsed.user_comment, None);

        for ch in parsed.original_url.chars() {
            prop_assert!(!ch.is_control(), "control char in URL: {:?}", parsed.original_url);
            prop_assert!(
                !"()[]<>\"{}|\\^`".contains(ch),
                "markdown-unsafe char {:?} in URL: {}",
                ch,
                parsed.original_url
            );
        }

        let reparsed = parse_message(&parsed.original_url).expect("canonical URL must reparse");
        prop_assert_eq!(reparsed.platform, parsed.platform);
        prop_assert_eq!(reparsed.original_url, parsed.original_url);
        prop_assert_eq!(reparsed.user_comment, None);
    }

    #[test]
    fn parser_spoiler_monotonicity_across_syntaxes((platform, url) in arb_supported_url()) {
        let expected = parse_message(&url).unwrap();
        for wrapped in [
            format!("||{url}||"),
            format!("|| {url} ||"),
            format!("||<{url}>||"),
            format!("||careful spoiler {url}||"),
        ] {
            let parsed = parse_message(&wrapped)
                .unwrap_or_else(|| panic!("spoiler form failed to parse: {wrapped}"));
            prop_assert_eq!(parsed.platform, platform);
            prop_assert!(parsed.is_spoiler, "spoiler leaked for: {}", wrapped);
            prop_assert_eq!(&parsed.original_url, &expected.original_url);
        }
        // Inline code `||` before a hidden link must not cancel its spoiler flag
        let after_code = format!("`||` ||{url}||");
        let parsed_code = parse_message(&after_code).unwrap();
        prop_assert!(parsed_code.is_spoiler, "inline code cancelled spoiler: {}", after_code);

        // Plain URL placed between two separate spoilers must NOT be treated as a spoiler
        let between = format!("||first|| {url} ||second||");
        let parsed_between = parse_message(&between).unwrap();
        prop_assert!(!parsed_between.is_spoiler, "plain URL between spoilers falsely marked: {}", between);
        prop_assert_eq!(parsed_between.user_comment.as_deref(), Some("||first||  ||second||"));
    }

    #[test]
    fn parser_scheme_is_case_insensitive((platform, url) in arb_supported_url()) {
        let upper = url.replacen("https://", "HTTPS://", 1);
        let a = parse_message(&url).unwrap();
        let b = parse_message(&upper).unwrap();
        prop_assert_eq!(a.platform, platform);
        prop_assert_eq!(b.platform, a.platform);
        prop_assert_eq!(b.original_url, a.original_url);
    }

    // ── 2. Utils Invariants ──────────────────────────────────────────────────

    #[test]
    fn truncate_chars_respects_bounds_and_utf8(s in "\\PC{0,300}", max in 0usize..200) {
        let out = truncate_chars(&s, max);
        prop_assert!(out.chars().count() <= max);
        if max == 0 {
            prop_assert!(out.is_empty());
        } else if s.chars().count() <= max {
            prop_assert_eq!(out, s);
        } else {
            prop_assert!(out.ends_with('…'));
            let without_ellipsis = out.strip_suffix('…').unwrap();
            prop_assert_eq!(without_ellipsis, without_ellipsis.trim_end());
        }
    }

    #[test]
    fn secret_matches_is_exact_even_above_512_bytes(
        prefix in "[a-zA-Z0-9]{0,600}",
        a_tail in "[a-zA-Z0-9]{0,16}",
        b_tail in "[a-zA-Z0-9]{0,16}",
    ) {
        let a = format!("{prefix}{a_tail}");
        let b = format!("{prefix}{b_tail}");
        prop_assert_eq!(secret_matches(&a, &b), a == b);
    }

    #[test]
    fn base64_encode_roundtrips_with_standard_decoder(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
        use base64::Engine;
        let encoded = base64_encode(&bytes);
        prop_assert_eq!(encoded.len(), bytes.len().div_ceil(3) * 4);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&encoded)
            .expect("valid base64");
        prop_assert_eq!(decoded, bytes);
    }

    // ── 3. Timestamp, HTML, Media Links, Webhook Name ────────────────────────

    #[test]
    fn parse_timestamp_never_panics_on_arbitrary_input(s in "\\PC{0,120}") {
        let _ = parse_timestamp(&s);
    }

    #[test]
    fn parse_timestamp_iso8601_offset_equivalence(
        year in 1970i32..2100,
        month in 1u8..=12,
        day in 1u8..=28,
        hour in 0u8..=23,
        min in 0u8..=59,
        sec in 0u8..=59,
        off_h in -12i8..=12,
    ) {
        let sign = if off_h < 0 { '-' } else { '+' };
        let abs_h = off_h.unsigned_abs();
        let utc_str = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z");
        let off_str = format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.123{sign}{abs_h:02}:00"
        );
        let utc = parse_timestamp(&utc_str).expect("valid UTC");
        let off = parse_timestamp(&off_str).expect("valid offset");
        prop_assert_eq!(off, utc - i64::from(off_h) * 3600);
    }

    #[test]
    fn unescape_html_is_single_pass_and_never_panics(s in "\\PC{0,200}") {
        let _ = unescape_html(&s);
        prop_assert_eq!(unescape_html("&amp;lt;"), "&lt;");
        prop_assert_eq!(unescape_html("&amp;amp;"), "&amp;");
    }

    #[test]
    fn strip_trailing_media_links_is_idempotent(s in "\\PC{0,200}") {
        let once = strip_trailing_media_links(&s);
        let twice = strip_trailing_media_links(&once);
        prop_assert_eq!(once, twice);
    }

    #[test]
    fn sanitize_webhook_name_satisfies_discord_rules(s in "\\PC{0,150}") {
        let name = sanitize_webhook_name(&s);
        prop_assert!(!name.is_empty());
        prop_assert!(name.chars().count() <= 80);
        let lower = name.to_ascii_lowercase();
        prop_assert!(!lower.contains("discord"));
        prop_assert!(!lower.contains("clyde"));
        prop_assert_ne!(lower.as_str(), "everyone");
        prop_assert_ne!(lower.as_str(), "here");
    }

    // ── 4. OpenGraph ─────────────────────────────────────────────────────────

    #[test]
    fn opengraph_never_panics_on_arbitrary_html(s in "\\PC{0,512}") {
        let _ = parse_open_graph(&s);
    }

    // ── 5. Settings & Policy ─────────────────────────────────────────────────

    #[test]
    fn role_filter_sanitize_idempotent_and_complement(
        raw_roles in prop::collection::vec("[0-9a-z ]{0,12}", 0..250),
        user_roles in prop::collection::vec(1u64..1000, 0..10),
    ) {
        let mut allow = RoleFilterSettings {
            mode: FilterMode::Allowlist,
            roles: raw_roles,
        };
        allow.sanitize();
        let snap = allow.clone();
        allow.sanitize();
        prop_assert_eq!(&allow, &snap);
        prop_assert!(allow.roles.len() <= 200);
        for r in &allow.roles {
            let n: u64 = r.parse().expect("canonical u64");
            prop_assert!(n > 0);
            prop_assert_eq!(r, &n.to_string());
        }

        let deny = RoleFilterSettings {
            mode: FilterMode::Blacklist,
            roles: allow.roles.clone(),
        };
        let role_ids: Vec<RoleId> = user_roles.iter().copied().map(RoleId::new).collect();
        prop_assert_eq!(allow.allows_role_ids(&role_ids), !deny.allows_role_ids(&role_ids));
    }

    #[test]
    fn settings_precedence_channel_beats_parent_beats_guild_beats_global(
        g_tw in any::<bool>(),
        guild_tw in any::<bool>(),
        parent_tw in any::<bool>(),
        chan_tw in any::<bool>(),
    ) {
        let modules = |twitter| {
            let mut modules = PlatformModules::default();
            *modules.get_mut(Module::Twitter) = twitter;
            Some(modules)
        };
        let scope = |twitter| Overrides { modules: modules(twitter), ..Default::default() };
        let mut settings = AppSettings::default();
        *settings.modules.get_mut(Module::Twitter) = g_tw;
        let mut guild = GuildOverride { sections: scope(guild_tw), ..Default::default() };
        guild.channels.insert("200".into(), scope(parent_tw));
        guild.channels.insert("300".into(), scope(chan_tw));
        settings.guilds.insert("100".into(), guild);

        let twitter = |guild: u64, channel: u64, parent: Option<u64>| {
            settings
                .get_message_settings(Some(GuildId::new(guild)), ChannelId::new(channel), parent.map(ChannelId::new))
                .enabled(Module::Twitter)
        };
        prop_assert_eq!(twitter(100, 300, Some(200)), chan_tw);
        prop_assert_eq!(twitter(100, 400, Some(200)), parent_tw);
        prop_assert_eq!(twitter(100, 400, None), guild_tw);
        prop_assert_eq!(twitter(999, 400, None), g_tw);
    }

    // ── 6. Visibility, Formatting, V2 Spoiler & Limit Invariants ─────────────

    #[test]
    fn visibility_decision_fail_closed_and_spoiler_dominant(
        sensitive in any::<bool>(),
        source_spoiler in any::<bool>(),
        manual_spoiler in any::<bool>(),
        channel_nsfw in prop::option::of(any::<bool>()),
        allow_in_nsfw in any::<bool>(),
    ) {
        let mut post = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/u/status/1",
            Author::new("U", "u"),
        );
        post.sensitive = sensitive;
        post.source_spoiler = source_spoiler;
        let mode = if allow_in_nsfw {
            SensitiveMode::AllowInNsfw
        } else {
            SensitiveMode::HideAlways
        };
        let decision = VisibilityDecision::for_post(&post, manual_spoiler, mode, channel_nsfw);
        if manual_spoiler || source_spoiler {
            prop_assert!(decision.hidden());
        }
        if sensitive && channel_nsfw != Some(true) {
            prop_assert!(decision.hidden());
        }
    }

    #[test]
    fn format_count_never_emits_1000_or_point_zero(n in any::<u64>()) {
        let s = format_count(n);
        prop_assert!(!s.starts_with("1000K") && !s.starts_with("1000M"));
        prop_assert!(![".0K", ".0M", ".0B"].iter().any(|suffix| s.ends_with(suffix)));
    }

    #[test]
    fn escape_markdown_preserves_underscores(s in "\\PC{0,120}") {
        let escaped = escape_markdown(&s);
        prop_assert_eq!(
            s.chars().filter(|&c| c == '_').count(),
            escaped.chars().filter(|&c| c == '_').count()
        );
    }

    #[test]
    fn v2_payload_never_leaks_hidden_quote_note_or_preview(
        secret in "[a-zA-Z]{6,24}",
        quote_secret in "[a-zA-Z]{6,24}",
        note_secret in "[a-zA-Z]{6,24}",
        preview_title in "[a-zA-Z]{6,24}",
    ) {
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/q/status/2",
            Author::new("Q", "q"),
        );
        quote.text = quote_secret.clone();
        quote.sensitive = true;

        let mut post = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/a/status/1",
            Author::new("A", "a"),
        );
        post.text = secret;
        post.community_note = Some(note_secret.clone());
        post.link_preview = Some(LinkPreview {
            url: "https://example.com".into(),
            title: Some(preview_title.clone()),
            description: None,
            site_name: Some("Example".into()),
            image: None,
        });
        post.quote = Some(Box::new(quote));
        post.media.push(Media {
            kind: MediaKind::Image,
            url: "https://pbs.twimg.com/media/1.jpg".into(),
            poster: None,
            width: None,
            height: None,
            duration: None,
            alt: None,
        });

        let mut resolved = ResolvedMedia::default();
        resolved.images.push("https://pbs.twimg.com/media/1.jpg".into());
        let options = RenderOptions::from_engine(&EngineSettings::default(), "twitter");
        let emojis = EmojiSettings::default();

        // Case 1: Parent is NOT hidden, but quote IS sensitive -> quote text must be spoilered!
        let payload_safe = build_payload(&make_card(&post, &resolved, &options, &emojis, false));
        let serialized_safe = payload_safe.to_string();
        prop_assert!(
            serialized_safe.contains("||") && serialized_safe.contains(&quote_secret),
            "sensitive quote must be spoilered"
        );

        // Case 2: Card IS hidden (manual spoiler) -> community note and link preview must be spoilered!
        let payload_hidden = build_payload(&make_card(&post, &resolved, &options, &emojis, true));
        let components = payload_hidden["components"][0]["components"]
            .as_array()
            .expect("container children");
        prop_assert!(components.len() <= 30);
        for comp in components {
            if let Some(content) = comp["content"].as_str()
                && (content.contains(&note_secret) || content.contains(&preview_title))
            {
                prop_assert!(
                    content.starts_with("||") && content.ends_with("||"),
                    "hidden card leaked unspoilered content: {}",
                    content
                );
            }
        }
    }

    #[test]
    fn spoil_embed_never_breaks_out_of_spoiler_or_exceeds_4096(
        title in "[a-zA-Z0-9 |#]{1,80}",
        desc in "[a-zA-Z0-9 |#\n]{1,6000}",
    ) {
        let mut post = BuiltinPost::new(
            Platform::Amazon,
            "https://www.amazon.com.tr/dp/B000000001",
            Author::new("Amazon", ""),
        );
        post.custom_card = Some(CustomCard {
            accent_color: None,
            components: vec![],
            buttons: vec![],
            video_components: None,
            embed: Some(serde_json::json!({
                "title": title,
                "description": desc,
            })),
        });
        let resolved = ResolvedMedia::default();
        let options = RenderOptions::from_engine(&EngineSettings::default(), "amazon");
        let emojis = EmojiSettings::default();
        let payload = build_payload(&make_card(&post, &resolved, &options, &emojis, true));
        if let Some(d) = payload["embeds"][0]["description"].as_str() {
            prop_assert!(d.chars().count() <= 4096, "embed description exceeded 4096 chars");
            prop_assert!(d.starts_with("||") && d.ends_with("||"));
            let inner = &d[2..d.len() - 2];
            prop_assert!(!inner.contains("||"), "spoiler breakout in embed: {}", d);
        }
    }

    #[test]
    fn http_host_classify_never_panics(s in "\\PC{0,256}") {
        let _ = HttpHost::classify(&s);
    }
}

#[test]
fn http_host_classify_strips_userinfo_before_port() {
    assert_eq!(
        HttpHost::classify("https://user:pass@api.spotify.com/v1/tracks"),
        HttpHost::Spotify
    );
}
