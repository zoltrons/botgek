use super::*;
use serenity::all::{ChannelId, GuildId};

fn temp_path(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("botgek-{tag}-{}-{nanos}.json", std::process::id()))
}

fn modules(twitter: bool) -> PlatformModules {
    let mut modules = PlatformModules::default();
    *modules.get_mut(Module::Twitter) = twitter;
    modules
}

#[test]
fn hand_written_ids_are_canonicalized() {
    let mut map: BTreeMap<String, u8> = [
        ("042", 1),
        ("+7", 2),
        ("0", 3),
        ("bad", 4),
        ("9", 5),
        ("09", 6),
    ]
    .map(|(key, value)| (key.to_string(), value))
    .into();
    canonicalize_ids(&mut map);
    assert_eq!(
        map,
        [("42", 1), ("7", 2), ("9", 5)]
            .map(|(k, v)| (k.to_string(), v))
            .into()
    );
}

#[test]
fn shared_browser_fixtures_match_rust_resolution() {
    let fixtures: serde_json::Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/settings-resolution.json"
    ))
    .unwrap();
    for fixture in fixtures.as_array().unwrap() {
        let mut settings: AppSettings = serde_json::from_value(fixture["global"].clone()).unwrap();
        if let Some(over) =
            serde_json::from_value::<Option<GuildOverride>>(fixture["override"].clone()).unwrap()
        {
            settings.guilds.insert("1".into(), over);
        }
        let result =
            serde_json::to_value(settings.get_guild_settings(Some(GuildId::new(1)))).unwrap();
        for (pointer, expected) in fixture["expected"].as_object().unwrap() {
            assert_eq!(
                result.pointer(pointer),
                Some(expected),
                "{}: {pointer}",
                fixture["name"]
            );
        }
    }
}

#[test]
fn settings_path_resolution() {
    let db = Path::new("data").join("botgek.db");
    let explicit = Path::new("/custom/settings.json");
    let cases: [(Option<&Path>, Option<&Path>, PathBuf); 3] = [
        (None, Some(&db), Path::new("data").join("settings.json")),
        (Some(explicit), Some(&db), explicit.to_path_buf()),
        (
            None,
            Some(Path::new(":memory:")),
            PathBuf::from("settings.json"),
        ),
    ];
    for (configured, database, expected) in cases {
        assert_eq!(resolve_settings_path_from(configured, database), expected);
    }
}

#[test]
fn atomic_save_round_trips_and_failed_write_keeps_file() {
    let path = temp_path("settings");
    let mut settings = AppSettings::default();
    settings.save_to(&path).unwrap();
    *settings.modules.get_mut(Module::Twitter) = false;
    settings.save_to(&path).unwrap();
    assert!(
        !AppSettings::load_from(&path, None)
            .unwrap()
            .modules
            .get(Module::Twitter)
    );
    let before = fs::read(&path).unwrap();
    assert!(settings.save_to(&path.join("cannot-write-here")).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    fs::remove_file(path).unwrap();
}

#[test]
fn unsupported_files_fail_closed_and_stay_untouched() {
    for content in [
        "invalid JSON",
        r#"{"schema_version": 1}"#,
        "{}",
        r#"{"schema_version": 3, "role_filter": {"mode": "allowlist", "roles": ["5"]}}"#,
    ] {
        let path = temp_path("bad-settings");
        fs::write(&path, content).unwrap();
        assert!(AppSettings::load_from(&path, None).is_err(), "{content}");
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn unsupported_seed_is_not_written_and_valid_seed_is_imported() {
    let seed = temp_path("seed");
    let path = temp_path("seeded");
    fs::write(&seed, r#"{"schema_version": 1}"#).unwrap();
    assert!(AppSettings::load_from(&path, Some(&seed)).is_err());
    assert!(
        !path.exists(),
        "a rejected seed must not create the settings file"
    );

    let mut valid = AppSettings::default();
    *valid.modules.get_mut(Module::Twitter) = false;
    valid.save_to(&seed).unwrap();
    let loaded = AppSettings::load_from(&path, Some(&seed)).unwrap();
    assert!(!loaded.modules.get(Module::Twitter));
    fs::remove_file(seed).unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn schema_two_loads_upgrades_and_keeps_pinned_blocks() {
    let path = temp_path("schema2");
    let pinned = GuildOverride {
        sections: Overrides {
            modules: Some(PlatformModules::default()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut old = AppSettings {
        schema_version: 2,
        ..Default::default()
    };
    old.guilds.insert("7".into(), pinned.clone());
    old.save_to(&path).unwrap();
    let loaded = AppSettings::load_from(&path, None).unwrap();
    assert_eq!(loaded.schema_version, SETTINGS_SCHEMA_VERSION);
    assert_eq!(
        loaded.guilds["7"], pinned,
        "a block equal to global stays pinned"
    );
    let reread: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(reread["schema_version"], SETTINGS_SCHEMA_VERSION);
    fs::remove_file(path).unwrap();
}

#[test]
fn partial_json_fills_defaults_and_skips_unknown_modules() {
    let json = r#"{"modules": {"twitter": false, "removed_module": false},
                   "role_filters": {"tiktok": {"mode": "allowlist", "roles": ["5"]}},
                   "ai": {"model": "test/model"}, "engine": {"max_video_mb": 9, "old_key": 1}}"#;
    let settings: AppSettings = serde_json::from_str(json).unwrap();
    let global = settings.get_guild_settings(None);
    assert!(!global.enabled(Module::Twitter));
    assert!(global.enabled(Module::Reddit) && global.enabled(Module::AiChat));
    assert_eq!(
        global.role_filter(Module::TikTok).mode,
        FilterMode::Allowlist
    );
    assert_eq!(
        global.role_filter(Module::Twitter),
        RoleFilterSettings::default()
    );
    assert_eq!(global.ai.model, "test/model");
    assert_eq!(global.engine.max_video_mb, 9);
    assert_eq!(
        global.engine.translation_target,
        EngineSettings::default().translation_target
    );
    let written = serde_json::to_value(&settings).unwrap();
    assert!(written["modules"].get("removed_module").is_none());
    assert_eq!(written["modules"]["ai_chat"], true);
    assert_eq!(written["schema_version"], 0, "missing version reads as 0");
}

#[test]
fn role_filter_modes() {
    let filter = |mode, roles: &[&str]| RoleFilterSettings {
        mode,
        roles: roles.iter().map(ToString::to_string).collect(),
    };
    let cases = [
        (FilterMode::Disabled, &["1"][..], &["1"][..], true),
        (FilterMode::Blacklist, &["1"], &["1"], false),
        (FilterMode::Blacklist, &["1"], &["2"], true),
        (FilterMode::Allowlist, &["1"], &["2", "1"], true),
        (FilterMode::Allowlist, &["1"], &[], false),
    ];
    for (mode, stored, user, allowed) in cases {
        assert_eq!(
            filter(mode, stored).allows_roles(user.iter().copied()),
            allowed,
            "{mode:?} {stored:?} {user:?}"
        );
    }
    let mut messy = filter(FilterMode::Allowlist, &[" 9 ", "0", "x", "3", "9"]);
    messy.sanitize();
    assert_eq!(messy.roles, ["3", "9"]);
    assert_eq!(
        serde_json::to_value(FilterMode::Allowlist).unwrap(),
        "allowlist"
    );
}

#[test]
fn emoji_resolution() {
    let cases = [
        // (stored, sanitized, accessor)
        ("", "", "💬"),
        (":comment:", REPLIES.custom, REPLIES.custom),
        ("<:comment:123>", "", "💬"),
        ("<:comment:1234>](https://evil.example)", "", "💬"),
        (
            "<a:rt:1553712344939495424>",
            "<a:rt:1553712344939495424>",
            "<a:rt:1553712344939495424>",
        ),
        ("💖", "💖", "💖"),
        ("this is not an emoji", "", "💬"),
        (":botgek_emoji:", "", "💬"),
    ];
    for (stored, sanitized, shown) in cases {
        let mut emojis = EmojiSettings {
            replies: stored.into(),
            ..Default::default()
        };
        assert_eq!(emojis.replies(), shown, "unsanitized {stored:?}");
        emojis.sanitize();
        assert_eq!(emojis.replies, sanitized, "{stored:?}");
        assert_eq!(emojis.replies(), shown, "sanitized {stored:?}");
    }
    for retired in QUOTE.retired {
        assert_eq!(
            EmojiSettings {
                quote: (*retired).into(),
                ..Default::default()
            }
            .quote(),
            QUOTE.custom
        );
    }
    for retired in TWITTER.retired {
        let emojis = EmojiSettings {
            twitter: format!(" {retired} "),
            ..Default::default()
        };
        assert_eq!(emojis.twitter(), Some(TWITTER.custom));
    }
    let empty = EmojiSettings {
        twitter: String::new(),
        quote: String::new(),
        ..Default::default()
    };
    assert_eq!((empty.twitter(), empty.quote()), (None, "↪"));
    let unknown = EmojiSettings {
        twitter: ":botgek_emoji:".into(),
        ..Default::default()
    };
    assert_eq!(
        unknown.twitter(),
        None,
        "unknown name falls back to the platform name"
    );
}

#[test]
fn engine_sanitize_clamps() {
    for (mb, target, want_mb, want_target) in [
        (0, " EN ", 1, "en"),
        (200, "pt-br", 100, "pt-br"),
        (8, "1x", 8, "tr"),
        (8, "<script>", 8, "tr"),
    ] {
        let mut engine = EngineSettings {
            max_video_mb: mb,
            translation_target: target.into(),
            ..Default::default()
        };
        engine.sanitize();
        assert_eq!(
            (engine.max_video_mb, engine.translation_target.as_str()),
            (want_mb, want_target)
        );
    }
}

#[test]
fn layered_precedence() {
    let (guild, parent, channel) = (GuildId::new(7), ChannelId::new(70), ChannelId::new(71));
    let mut settings = AppSettings::default();
    settings.engine.max_video_mb = 9;
    let mut over = GuildOverride {
        sections: Overrides {
            modules: Some(modules(false)),
            ..Default::default()
        },
        ..Default::default()
    };
    let ai = AiSettings {
        model: String::new(),
        system_prompt: "parent".into(),
    };
    over.channels.insert(
        parent.to_string(),
        Overrides {
            modules: Some(modules(true)),
            ai: Some(ai),
            ..Default::default()
        },
    );
    let engine = EngineSettings {
        max_video_mb: 2,
        ..Default::default()
    };
    over.channels.insert(
        channel.to_string(),
        Overrides {
            engine: Some(engine),
            ..Default::default()
        },
    );
    settings.guilds.insert(guild.to_string(), over);

    let resolve = |guild, parent| settings.get_message_settings(guild, channel, parent);
    // (guild, parent, twitter, max_video_mb, system prompt)
    let cases = [
        (Some(guild), Some(parent), true, 2, "parent"),
        (
            Some(guild),
            None,
            false,
            2,
            settings.ai.system_prompt.as_str(),
        ),
        (
            None,
            Some(parent),
            true,
            9,
            settings.ai.system_prompt.as_str(),
        ),
        (
            Some(GuildId::new(8)),
            None,
            true,
            9,
            settings.ai.system_prompt.as_str(),
        ),
    ];
    for (guild, parent, twitter, mb, prompt) in cases {
        let got = resolve(guild, parent);
        assert_eq!(
            (
                got.enabled(Module::Twitter),
                got.engine.max_video_mb,
                got.ai.system_prompt.as_str()
            ),
            (twitter, mb, prompt),
            "{guild:?} {parent:?}"
        );
        assert_eq!(
            got.ai.model, settings.ai.model,
            "empty AI model is filled from the wider scope"
        );
    }
    assert!(
        !settings
            .get_guild_settings(Some(guild))
            .enabled(Module::Twitter)
    );
}

#[test]
fn sanitize_drops_empty_and_invalid_overrides_and_serializes_sparse() {
    let mut settings = AppSettings::default();
    let mut over = GuildOverride {
        sections: Overrides {
            modules: Some(modules(false)),
            ..Default::default()
        },
        ..Default::default()
    };
    over.channels.insert(
        "042".into(),
        Overrides {
            ai: Some(AiSettings::default()),
            ..Default::default()
        },
    );
    over.channels.insert("43".into(), Overrides::default());
    settings.guilds.insert("07".into(), over);
    settings.guilds.insert("8".into(), GuildOverride::default());
    settings
        .guilds
        .insert("bad".into(), GuildOverride::default());
    settings.sanitize();

    assert_eq!(settings.guilds.keys().collect::<Vec<_>>(), ["7"]);
    let json = serde_json::to_value(&settings.guilds["7"]).unwrap();
    let keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        ["channels", "modules"],
        "sections are flattened, unset ones omitted"
    );
    assert_eq!(
        json["channels"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["42"]
    );
}

#[test]
fn sensitive_mode_wire_names_and_safe_default() {
    assert_eq!(
        EngineSettings::default().sensitive_mode,
        SensitiveMode::HideAlways
    );
    for (mode, wire) in [
        (SensitiveMode::HideAlways, "hide_always"),
        (SensitiveMode::AllowInNsfw, "allow_in_nsfw"),
    ] {
        assert_eq!(serde_json::to_value(mode).unwrap(), wire);
    }
}
