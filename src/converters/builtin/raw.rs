//! Raw Discord REST sending.
//!
//! serenity 0.12 has no type-safe builders for Components V2 (Container / Media Gallery), so the
//! body is built with `serde_json` and sent straight to the Discord REST endpoint. The
//! `multipart/form-data` body for file uploads is built by hand (no extra crate).

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serenity::all::{ChannelId, CreateAttachment, MessageId, WebhookId};

use super::DISCORD_USER_AGENT;
pub use super::transport::Error as DiscordError;
#[cfg(test)]
use super::transport::retry_after as extract_retry_after;

/// Discord REST base (API v10).
pub const API_BASE: &str = "https://discord.com/api/v10";
/// Timeout for requests with a media upload.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(90);
static BOUNDARY_COUNTER: AtomicU64 = AtomicU64::new(0);

fn message_request(
    client: &reqwest::Client,
    url: &str,
    payload: &serde_json::Value,
    files: &[CreateAttachment],
) -> Result<reqwest::RequestBuilder, DiscordError> {
    message_request_with(reqwest::Method::POST, client, url, payload, files)
}

fn message_request_with(
    method: reqwest::Method,
    client: &reqwest::Client,
    url: &str,
    payload: &serde_json::Value,
    files: &[CreateAttachment],
) -> Result<reqwest::RequestBuilder, DiscordError> {
    if !super::components::fits_message(payload) {
        return Err(DiscordError::InvalidPayload);
    }
    let json = serde_json::to_string(payload).map_err(|_| DiscordError::InvalidPayload)?;
    let request = client
        .request(method, url)
        .header("user-agent", DISCORD_USER_AGENT)
        .timeout(UPLOAD_TIMEOUT);
    Ok(if files.is_empty() {
        request
            .header("content-type", "application/json")
            .body(json)
    } else {
        // Build once; Request::try_clone shares reqwest's immutable byte body on 429 retries.
        let (boundary, body) = build_multipart(&json, files);
        request
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
    })
}

/// Sends a message to a channel and returns its id.
pub async fn send_channel_message(
    client: &reqwest::Client,
    token: &str,
    channel_id: ChannelId,
    payload: &serde_json::Value,
    files: &[CreateAttachment],
) -> Result<MessageId, DiscordError> {
    let url = format!("{API_BASE}/channels/{}/messages", channel_id.get());
    // `username`/`avatar_url` are webhook-only fields: not sent with a channel message.
    let payload = payload_without_fields(payload, &["username", "avatar_url"]);
    let request = message_request(client, &url, &payload, files)?
        .header("authorization", format!("Bot {token}"));
    let body = super::transport::send(client, request, format!("channel:{channel_id}")).await?;
    parse_message_id(&body).map_err(|_| DiscordError::Ambiguous)
}

/// Replaces the **original response** of an interaction (the deferred "thinking" message) with the
/// card.
///
/// In DMs/group DMs the bot is not a channel member and cannot send a normal message; user-install
/// interactions can only respond through the interaction token. The endpoint is `PATCH
/// /webhooks/{application_id}/{token}/messages/@original`; the token in the URL authenticates it,
/// so no bot authorization is needed.
pub async fn edit_interaction_response(
    client: &reqwest::Client,
    application_id: u64,
    token: &str,
    payload: &serde_json::Value,
    files: &[CreateAttachment],
) -> Result<MessageId, DiscordError> {
    let url = format!("{API_BASE}/webhooks/{application_id}/{token}/messages/@original");
    // An interaction response has no webhook identity or message reference.
    let payload = payload_without_fields(payload, &["username", "avatar_url", "message_reference"]);
    let request = message_request_with(reqwest::Method::PATCH, client, &url, &payload, files)?;
    let body = super::transport::send(client, request, interaction_route(token)).await?;
    parse_message_id(&body).map_err(|_| DiscordError::Ambiguous)
}

/// Edits an existing message in place (`PATCH`). With `bot_token` it is authorized as the bot
/// (channel message), otherwise by the webhook token in the URL. The body's `attachments` list only
/// new files, so old attachments disappear from the message.
pub async fn edit_message(
    client: &reqwest::Client,
    url: &str,
    bot_token: Option<&str>,
    route: String,
    payload: &serde_json::Value,
    files: &[CreateAttachment],
) -> Result<MessageId, DiscordError> {
    let payload = payload_without_fields(payload, &["username", "avatar_url", "message_reference"]);
    let mut request = message_request_with(reqwest::Method::PATCH, client, url, &payload, files)?;
    if let Some(token) = bot_token {
        request = request.header("authorization", format!("Bot {token}"));
    }
    let body = super::transport::send(client, request, route).await?;
    parse_message_id(&body).map_err(|_| DiscordError::Ambiguous)
}

/// One route per interaction, so a large upload does not hold up other users' cards and buttons.
/// The route is only an in-memory lock/wait key and is not logged.
fn interaction_route(token: &str) -> String {
    format!("interaction:{token}")
}

/// Reads the message an interaction belongs to as **raw JSON**.
///
/// For a component interaction `@original` is the message with the button. The serenity 0.12
/// message model loses Components V2 components (Container / Section / Text Display), so handlers
/// that update a message in place take the component tree from here.
pub async fn get_interaction_original(
    client: &reqwest::Client,
    application_id: u64,
    token: &str,
) -> Result<serde_json::Value, DiscordError> {
    let url = format!("{API_BASE}/webhooks/{application_id}/{token}/messages/@original");
    let request = client
        .get(url)
        .header("user-agent", DISCORD_USER_AGENT)
        .timeout(Duration::from_secs(10));
    let body = super::transport::send(client, request, interaction_route(token)).await?;
    serde_json::from_str(&body).map_err(|_| DiscordError::Ambiguous)
}

/// Reads channel messages as **raw JSON**: the given `message`, or else the newest `limit` messages
/// (an array). The serenity 0.12 message model loses the text of Components V2 cards, so commands
/// that need the link inside a card use this.
pub async fn get_channel_messages(
    client: &reqwest::Client,
    token: &str,
    channel_id: ChannelId,
    message: Option<MessageId>,
    limit: u8,
) -> Result<serde_json::Value, DiscordError> {
    let url = match message {
        Some(id) => format!(
            "{API_BASE}/channels/{}/messages/{}",
            channel_id.get(),
            id.get()
        ),
        None => format!(
            "{API_BASE}/channels/{}/messages?limit={limit}",
            channel_id.get()
        ),
    };
    let request = client
        .get(url)
        .header("authorization", format!("Bot {token}"))
        .header("user-agent", DISCORD_USER_AGENT)
        .timeout(Duration::from_secs(10));
    let body = super::transport::send(client, request, format!("channel:{channel_id}")).await?;
    serde_json::from_str(&body).map_err(|_| DiscordError::Ambiguous)
}

/// Execute address of a webhook.
///
/// `wait=true`: Discord returns the created message (its id is needed for the delete record).
/// `with_components=true`: without it Discord ignores the components of a webhook message.
/// `thread_id`: sends the message to a **thread** (or forum post); webhooks cannot be created in
/// threads, so the webhook lives in the parent channel and this parameter picks the target.
pub fn execute_webhook_url(
    webhook_id: WebhookId,
    token: &str,
    thread_id: Option<ChannelId>,
) -> String {
    match thread_id {
        Some(thread) => format!(
            "{API_BASE}/webhooks/{}/{}?wait=true&with_components=true&thread_id={}",
            webhook_id.get(),
            token,
            thread.get()
        ),
        None => format!(
            "{API_BASE}/webhooks/{}/{}?wait=true&with_components=true",
            webhook_id.get(),
            token
        ),
    }
}

/// Executes the webhook (`wait=true`) and returns the id of the created message. With `thread_id`
/// the message goes to that thread/forum post.
pub async fn execute_webhook(
    client: &reqwest::Client,
    webhook_id: WebhookId,
    token: &str,
    thread_id: Option<ChannelId>,
    payload: &serde_json::Value,
    files: &[CreateAttachment],
) -> Result<Option<MessageId>, DiscordError> {
    let url = execute_webhook_url(webhook_id, token, thread_id);
    // Discord's Execute Webhook endpoint does not support `message_reference` (it returns 400 Bad
    // Request).
    let payload = payload_without_fields(payload, &["message_reference"]);
    let request = message_request(client, &url, &payload, files)?;
    let body = super::transport::send(client, request, format!("hook_exec:{webhook_id}")).await?;
    parse_message_id(&body)
        .map(Some)
        .map_err(|_| DiscordError::Ambiguous)
}

fn payload_without_fields<'a>(
    payload: &'a serde_json::Value,
    fields: &[&str],
) -> Cow<'a, serde_json::Value> {
    let Some(object) = payload.as_object() else {
        return Cow::Borrowed(payload);
    };
    if !fields.iter().any(|field| object.contains_key(*field)) {
        return Cow::Borrowed(payload);
    }

    let mut payload = payload.clone();
    if let Some(object) = payload.as_object_mut() {
        for field in fields {
            object.remove(*field);
        }
    }
    Cow::Owned(payload)
}

/// Lists a channel's webhooks (needs the Manage Webhooks permission).
pub async fn list_channel_webhooks(
    client: &reqwest::Client,
    bot_token: &str,
    channel_id: ChannelId,
) -> Result<Vec<serde_json::Value>, DiscordError> {
    let url = format!("{API_BASE}/channels/{}/webhooks", channel_id.get());

    let request = client
        .get(&url)
        .header("user-agent", DISCORD_USER_AGENT)
        .header("authorization", format!("Bot {bot_token}"))
        .timeout(UPLOAD_TIMEOUT);
    let body = super::transport::send(client, request, format!("hook_list:{channel_id}")).await?;
    serde_json::from_str(&body).map_err(|_| DiscordError::Unavailable)
}

/// Adds a new webhook to a channel.
pub async fn create_channel_webhook(
    client: &reqwest::Client,
    bot_token: &str,
    channel_id: ChannelId,
    name: &str,
) -> Result<serde_json::Value, DiscordError> {
    let url = format!("{API_BASE}/channels/{}/webhooks", channel_id.get());

    let request = client
        .post(&url)
        .header("user-agent", DISCORD_USER_AGENT)
        .header("authorization", format!("Bot {bot_token}"))
        .json(&serde_json::json!({"name": name}))
        .timeout(UPLOAD_TIMEOUT);
    let body = super::transport::send(client, request, format!("hook_create:{channel_id}")).await?;
    serde_json::from_str(&body).map_err(|_| DiscordError::Ambiguous)
}

/// Extracts id and token from webhook JSON.
pub fn webhook_credentials(value: &serde_json::Value) -> Option<(WebhookId, String)> {
    let id = value.get("id")?.as_str()?.parse::<u64>().ok()?;
    let token = value.get("token")?.as_str()?.to_string();
    Some((WebhookId::new(id), token))
}

/// Builds the `multipart/form-data` body: `payload_json` + `files[n]` parts.
pub fn build_multipart(payload_json: &str, files: &[CreateAttachment]) -> (String, Vec<u8>) {
    let boundary = boundary();
    let mut body: Vec<u8> = Vec::with_capacity(payload_json.len() + 512);

    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\n\
             Content-Type: application/json\r\n\r\n{payload_json}\r\n"
        )
        .as_bytes(),
    );

    for (index, file) in files.iter().enumerate() {
        let filename = escape_filename(&file.filename);
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"files[{index}]\"; \
                 filename=\"{filename}\"\r\nContent-Type: {}\r\n\r\n",
                mime_for_filename(&file.filename)
            )
            .as_bytes(),
        );
        body.extend_from_slice(&file.data);
        body.extend_from_slice(b"\r\n");
    }

    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (boundary, body)
}

/// Unique multipart boundary for each request.
fn boundary() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let counter = BOUNDARY_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("botgek-{nanos:x}-{counter:x}")
}

/// Writes a file name safely into the `Content-Disposition` header.
fn escape_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if matches!(c, '"' | '\\') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// Media type by file name (Discord tells videos from images by extension).
pub fn mime_for_filename(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "mp4" => "video/mp4",
        "m4v" => "video/x-m4v",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

/// Extracts the message id from a response body.
pub fn parse_message_id(body: &str) -> Result<MessageId, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("Response could not be parsed: {e}"))?;
    value
        .get("id")
        .and_then(|id| id.as_str())
        .and_then(|id| id.parse::<u64>().ok())
        .map(MessageId::new)
        .ok_or_else(|| "No message id in the response".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_url_targets_threads_with_thread_id() {
        let webhook = WebhookId::new(42);

        let plain = execute_webhook_url(webhook, "tok", None);
        assert!(
            plain.ends_with("/webhooks/42/tok?wait=true&with_components=true"),
            "address: {plain}"
        );
        assert!(
            !plain.contains("thread_id"),
            "no parameter may be added without a thread: {plain}"
        );

        // Thread/forum post: webhook in the parent channel, message sent to the post with
        // `thread_id`.
        let threaded = execute_webhook_url(webhook, "tok", Some(ChannelId::new(777)));
        assert!(
            threaded.contains("?wait=true&with_components=true&thread_id=777"),
            "adres: {threaded}"
        );
    }

    #[test]
    fn multipart_body_carries_payload_and_files() {
        let payload = r#"{"flags":32768}"#;
        let files = vec![
            CreateAttachment::bytes(vec![1, 2, 3], "video.mp4"),
            CreateAttachment::bytes(vec![9], "photo.jpg"),
        ];

        let (boundary, body) = build_multipart(payload, &files);
        let text = String::from_utf8_lossy(&body);

        assert!(text.contains(&format!("--{boundary}\r\n")));
        assert!(text.contains("Content-Disposition: form-data; name=\"payload_json\""));
        assert!(
            text.contains("Content-Type: application/json"),
            "the payload type is missing"
        );
        assert!(text.contains(payload));
        assert!(text.contains("name=\"files[0]\"; filename=\"video.mp4\""));
        assert!(text.contains("Content-Type: video/mp4"));
        assert!(text.contains("name=\"files[1]\"; filename=\"photo.jpg\""));
        assert!(text.contains("Content-Type: image/jpeg"));
        assert!(text.trim_end().ends_with(&format!("--{boundary}--")));
        // File bytes are added to the body raw
        assert!(body.windows(3).any(|window| window == [1, 2, 3]));
    }

    #[test]
    fn multipart_boundaries_are_unique() {
        let (first, _) = build_multipart("{}", &[]);
        let (second, _) = build_multipart("{}", &[]);
        assert_ne!(first, second);
    }

    #[test]
    fn attachment_filenames_are_escaped() {
        assert_eq!(escape_filename("a\"b\\c.mp4"), "a_b_c.mp4");
        let (boundary, body) =
            build_multipart("{}", &[CreateAttachment::bytes(vec![], "we\"ird.mp4")]);
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains(&format!("--{boundary}")));
        assert!(text.contains("filename=\"we_ird.mp4\""));
    }

    #[test]
    fn media_types_follow_the_extension() {
        assert_eq!(mime_for_filename("SPOILER_video.mp4"), "video/mp4");
        assert_eq!(mime_for_filename("photo.JPG"), "image/jpeg");
        assert_eq!(mime_for_filename("clip.webm"), "video/webm");
        assert_eq!(mime_for_filename("bilinmeyen"), "application/octet-stream");
    }

    #[test]
    fn retry_after_is_extracted_from_header_and_body() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("retry-after", "1.5".parse().unwrap());
        assert_eq!(
            extract_retry_after(&headers, "{}"),
            Duration::from_millis(1500)
        );

        let headers_empty = reqwest::header::HeaderMap::new();
        let body = r#"{"retry_after": 2.25}"#;
        assert_eq!(
            extract_retry_after(&headers_empty, body),
            Duration::from_millis(2250)
        );
    }

    #[test]
    fn message_ids_are_parsed_from_the_response() {
        assert_eq!(
            parse_message_id(r#"{"id":"123456789012345678","content":""}"#).unwrap(),
            MessageId::new(123_456_789_012_345_678)
        );
        assert!(parse_message_id("{}").is_err());
        assert!(parse_message_id("invalid").is_err());
    }

    #[test]
    fn payload_field_filter_avoids_unneeded_clones() {
        let unchanged = serde_json::json!({"content": "hello"});
        let filtered = payload_without_fields(&unchanged, &["username", "avatar_url"]);
        assert!(matches!(&filtered, Cow::Borrowed(_)));
        assert_eq!(filtered.as_ref(), &unchanged);

        let webhook_payload = serde_json::json!({
            "content": "hello",
            "username": "webhook",
            "avatar_url": "https://example.test/avatar.png"
        });
        let filtered = payload_without_fields(&webhook_payload, &["username", "avatar_url"]);
        assert!(matches!(&filtered, Cow::Owned(_)));
        assert_eq!(filtered.as_ref(), &serde_json::json!({"content": "hello"}));
        assert_eq!(webhook_payload["username"], "webhook");
    }
}
