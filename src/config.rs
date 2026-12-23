use std::env;
pub const DEFAULT_REDDIT_CLIENT_ID: &str = "ohXpoqrZYub1kg";

#[derive(Clone)]
pub struct Config {
    pub discord_token: String,
    pub delete_original: bool,
    /// Groq key (`GROQ_API_KEY`): text chat and web search.
    pub groq_api_key: Option<String>,
    /// Gemini key (`GEMINI_API_KEY`): image reading and fallback.
    pub gemini_api_key: Option<String>,
    /// Reddit OAuth client id (`REDDIT_CLIENT_ID`).
    ///
    /// Reddit blocks unauthenticated `.json` requests with 403. The bot gets a bearer token through
    /// the **`installed_client`** flow used by redlib (public client id, no user permission) and
    /// reads from `oauth.reddit.com`. The default is the public id embedded in the project (same as
    /// redlib); set your own Reddit app's id in `.env` to replace it. It is not a secret.
    pub reddit_client_id: String,
    /// Instagram session cookie (`sessionid`), read only from `.env`.
    ///
    /// Instagram does not give the reel/video mp4 (or all carousel images) to clients without a
    /// login. With this value the bot reads the post from Instagram's app API
    /// (`/api/v1/media/{pk}/info/`) and puts the video on the card. It is a secret and never
    /// written to `settings.json`.
    pub instagram_sessionid: Option<String>,
    /// `auth_token` cookie of an X account, only for Grok translations.
    pub x_auth_token: Option<String>,
    pub web_port: u16,
    /// Development server (`DEV_GUILD_ID`). If set, slash commands are registered only there
    /// instead of globally and appear at once. Server commands have no user install or DM contexts,
    /// so use it only for a development bot.
    pub dev_guild_id: Option<serenity::all::GuildId>,
    /// Discord user id of the bot owner (`OWNER_ID`). The owner can refresh any card with Apps →
    /// Yenile; others only the cards they shared.
    pub owner_id: Option<serenity::all::UserId>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("discord_token", &"[REDACTED]")
            .field("delete_original", &self.delete_original)
            .field(
                "groq_api_key",
                &self.groq_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "gemini_api_key",
                &self.gemini_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("reddit_client_id", &self.reddit_client_id)
            .field(
                "instagram_sessionid",
                &self.instagram_sessionid.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "x_auth_token",
                &self.x_auth_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("web_port", &self.web_port)
            .field("dev_guild_id", &self.dev_guild_id)
            .field("owner_id", &self.owner_id)
            .finish()
    }
}

/// Interprets a boolean environment value; `None` if unknown.
///
/// `yes/no`, `on/off`, `1/0`, `true/false` are accepted regardless of case and surrounding
/// whitespace.
pub fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Reads a boolean environment variable; `default` if missing or invalid (with a warning if
/// invalid).
pub fn env_bool(name: &str, default: bool) -> bool {
    match env::var(name) {
        Ok(raw) => parse_bool(&raw).unwrap_or_else(|| {
            tracing::warn!("{name}={raw:?} not recognized; using the default {default}");
            default
        }),
        Err(_) => default,
    }
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let discord_token = env::var("DISCORD_TOKEN").map_err(|_| {
            "ERROR: environment variable DISCORD_TOKEN not found. Please check the .env file."
                .to_string()
        })?;

        let delete_original = env_bool("DELETE_ORIGINAL", true);

        let api_key = |name| env::var(name).ok().filter(|k| !k.trim().is_empty());
        let groq_api_key = api_key("GROQ_API_KEY");
        let gemini_api_key = api_key("GEMINI_API_KEY");

        // Reddit is read through the `installed_client` OAuth flow because it blocks
        // unauthenticated `.json` requests; the client id is public and can be changed in `.env`.
        let reddit_client_id = env::var("REDDIT_CLIENT_ID")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_REDDIT_CLIENT_ID.to_string());

        // Instagram session cookie: read only from the environment (a secret, never written to a
        // file).
        let instagram_sessionid = env::var("INSTAGRAM_SESSIONID")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());

        // X login cookie: a secret too. The value goes into a header, so only its real form (hex) is
        // accepted.
        let x_auth_token = env::var("X_AUTH_TOKEN")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_hexdigit()));

        let web_port = match env::var("WEB_PORT") {
            Ok(raw) => raw.trim().parse::<u16>().unwrap_or_else(|_| {
                tracing::warn!("WEB_PORT={raw:?} is invalid; using 3000");
                3000
            }),
            Err(_) => 3000,
        };

        let dev_guild_id = match env::var("DEV_GUILD_ID") {
            Ok(raw) if !raw.trim().is_empty() => match raw.trim().parse::<u64>() {
                Ok(id) if id != 0 => Some(serenity::all::GuildId::new(id)),
                _ => {
                    tracing::warn!(
                        "DEV_GUILD_ID={raw:?} is invalid; commands will be registered globally"
                    );
                    None
                }
            },
            _ => None,
        };

        let owner_id = match env::var("OWNER_ID") {
            Ok(raw) if !raw.trim().is_empty() => match raw.trim().parse::<u64>() {
                Ok(id) if id != 0 => Some(serenity::all::UserId::new(id)),
                _ => {
                    tracing::warn!("OWNER_ID={raw:?} is invalid; owner commands are off");
                    None
                }
            },
            _ => None,
        };

        Ok(Self {
            discord_token,
            delete_original,
            groq_api_key,
            gemini_api_key,
            reddit_client_id,
            instagram_sessionid,
            x_auth_token,
            web_port,
            dev_guild_id,
            owner_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn booleans_accept_common_spellings_and_reject_unknown() {
        for raw in ["1", "true", " TRUE ", "yes", "On"] {
            assert_eq!(parse_bool(raw), Some(true), "{raw}");
        }
        for raw in ["0", "false", "no", " off", "FALSE"] {
            assert_eq!(parse_bool(raw), Some(false), "{raw}");
        }
        assert_eq!(parse_bool("maybe"), None);
    }
}
