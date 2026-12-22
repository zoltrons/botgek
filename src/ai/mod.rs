//! AI chat client: Groq (text, with web search) and Gemini (images, fallback).
//!
//! Both providers offer an OpenAI-compatible `/chat/completions`. Text requests go to Groq first,
//! whose model looks up current information itself with `browser_search`. Requests with images go
//! to Gemini first, because Groq's models cannot read images. On temporary failures (network error,
//! timeout, rate limit, empty response) the other provider is tried while the time budget allows.
//! Only providers with a key are used.
//!
//! For compatibility the request uses the narrowest common form: one `system` and one `user`
//! message. The reply chain and the replied-to message are written into the user message as context
//! instead of separate `assistant` turns; some models' chat templates reject turns that start with
//! `assistant` or break the order. With images the `user` content becomes text + `image_url` parts.
//!
//! Privacy (least data): the request carries no identity (no `user` field) and [`discord`] replaces
//! the people in the conversation with pseudonyms. Groq does not store prompts by default; Gemini's
//! free tier may use them for Google's product development.
//!
//! The prompts are in Turkish on purpose: they shape the bot's Turkish replies.

pub mod discord;

use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tracing::{error, info, warn};

use crate::utils::truncate_chars;

/// Default Groq model (changed with `ai.model` in the settings).
pub const DEFAULT_MODEL: &str = "openai/gpt-oss-120b";
/// Gemini model used for requests with images and when Groq fails.
const GEMINI_MODEL: &str = "gemini-3.5-flash-lite";

const GROQ_ENDPOINT: &str = "https://api.groq.com/openai/v1/chat/completions";
const GEMINI_ENDPOINT: &str =
    "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions";

/// Hard limits for an individual provider call. These are deliberately kept
/// here, next to the request construction, so callers cannot accidentally
/// bypass them by using a different prompt path.
pub const MAX_PROMPT_CHARS: usize = 8_000;
pub const MAX_RESPONSE_BYTES: usize = 1_048_576;
pub const MAX_REPLY_CHARS: usize = 8_000;
/// Maximum characters taken from the replied-to message into the prompt.
const MAX_CONTEXT_CHARS: usize = 1_500;
/// Maximum characters taken from each older message of the reply chain.
const MAX_HISTORY_CHARS: usize = 600;
const MAX_MODEL_CHARS: usize = 256;
const MAX_IN_FLIGHT_REQUESTS: usize = 2;
/// Total budget for the visible reply + reasoning. On reasoning models `max_tokens` includes
/// thinking; a small budget ends with `finish_reason: "length"` and empty content.
const MAX_COMPLETION_TOKENS: u32 = 2_048;
const TEMPERATURE: f32 = 0.9;
/// Limit of each provider call, so a hanging first provider does not block the fallback; a request
/// holds a slot for at most ~2×20 s.
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(20);

const SAFETY_GUARDRAIL: &str = "\n\n[KRİTİK GÜVENLİK TALİMATI]: Yanıtlarında ASLA '@everyone' veya '@here' etiketlerini KULLANMA. Kullanıcıları veya rolleri etiketleme. Bu kural kesindir ve çiğnenemez.\n[BİÇİM]: Yanıtın bir Discord mesajı olarak gösterilecek; 2000 karakteri geçme. Düşünme sürecini değil, yalnızca son cevabı yaz.\n[GİZLİLİK]: Konuşmadaki kişiler gizlilik için \"Kişi A\" gibi takma adlarla, seninle konuşan kişi \"Kullanıcı\" olarak gösterilir. Gerçek isimlerini sorma veya uydurma.";

/// Do not queue an unbounded number of provider calls. The handler already has
/// a per-user cooldown; this guard protects the whole process from a burst of
/// users or from a slow provider holding tasks indefinitely.
static AI_IN_FLIGHT: std::sync::LazyLock<Arc<Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(Semaphore::new(MAX_IN_FLIGHT_REQUESTS)));

/// Is there a free provider slot? The caller asks before spending the user/server budget: a request
/// sent to a full slot would waste it and post an error notice.
pub fn has_capacity() -> bool {
    AI_IN_FLIGHT.available_permits() > 0
}

// Error types

/// Why a provider call failed. The details are for logs only; the caller picks the Discord text by
/// type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AiError {
    /// The process-wide limit of concurrent requests is reached.
    #[error("AI request limit reached")]
    Busy,
    /// The model name is invalid or too long.
    #[error("invalid model: {0}")]
    InvalidModel(String),
    /// Connection failed or the response could not be read.
    #[error("AI connection error: {0}")]
    Network(String),
    /// The request timed out (client or HTTP 408).
    #[error("AI request timed out")]
    Timeout,
    /// HTTP 429 / `rate_limit_exceeded`.
    #[error("AI rate limit (429): {0}")]
    RateLimited(String),
    /// HTTP 401: the key is invalid or disabled.
    #[error("AI authentication error (401): {0}")]
    Auth(String),
    /// HTTP 403: blocked by moderation, a guardrail or permissions.
    #[error("AI request blocked (403): {0}")]
    Blocked(String),
    /// HTTP 400: invalid request (e.g. an unsupported parameter).
    #[error("AI invalid request (400): {0}")]
    BadRequest(String),
    /// HTTP 404: the model does not exist or the account has no access.
    #[error("AI model not found (404): {0}")]
    NoProvider(String),
    /// HTTP 502/503 and other 5xx: the model is down or no provider is available.
    #[error("AI model unavailable: {0}")]
    Unavailable(String),
    /// The model spent the budget on thinking: `finish_reason: "length"` with empty content.
    #[error("the model spent its token budget on thinking (finish_reason: length, empty content)")]
    Truncated,
    /// A successful response arrived but contains no text.
    #[error("AI returned an empty response")]
    Empty,
    /// The response could not be parsed or exceeded the size limit.
    #[error("AI response unreadable: {0}")]
    Malformed(String),
}

impl AiError {
    /// Maps an error code (HTTP status or `error.code` in the body) to a type.
    fn from_code(code: u16, message: String) -> Self {
        match code {
            400 => AiError::BadRequest(message),
            401 => AiError::Auth(message),
            403 => AiError::Blocked(message),
            404 => AiError::NoProvider(message),
            408 => AiError::Timeout,
            429 => AiError::RateLimited(message),
            _ => AiError::Unavailable(format!("{code}: {message}")),
        }
    }
}

// Request

/// A context message; the speaker's name is already a pseudonym.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMessage {
    /// "Kullanıcı", "Kişi A", or "Sen" for the bot itself.
    pub speaker: String,
    pub text: String,
}

/// Image added to the request (a `data:` address; the provider never gets the Discord CDN link).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageInput {
    pub data_url: String,
    /// Did the image come from the replied-to message or from the user's own?
    pub from_reply: bool,
}

/// Surroundings of the user's message: reply chain, replied-to message, images, emojis.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conversation {
    /// The chain before the replied-to message, oldest first.
    pub history: Vec<ContextMessage>,
    /// The message the user directly replied to.
    pub replied: Option<ContextMessage>,
    pub images: Vec<ImageInput>,
    /// Number of images that could not be added because of size/format.
    pub skipped_images: usize,
    /// Names of the server's custom emojis the bot can use.
    pub emojis: Vec<String>,
}

/// A single AI chat request. No field carries the user's identity.
pub struct ChatPrompt<'a> {
    pub model: &'a str,
    pub system_prompt: &'a str,
    pub user_prompt: &'a str,
    pub conversation: &'a Conversation,
}

/// API keys; AI chat is on if at least one is set.
#[derive(Clone, Copy, Default)]
pub struct Keys<'a> {
    pub groq: Option<&'a str>,
    pub gemini: Option<&'a str>,
}

impl Keys<'_> {
    pub fn any(&self) -> bool {
        self.groq.is_some() || self.gemini.is_some()
    }
}

// Response

#[derive(Deserialize)]
struct ChatCompletionResponse {
    #[serde(default)]
    choices: Option<Vec<ChatChoice>>,
    #[serde(default)]
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct ChatChoice {
    #[serde(default)]
    message: Option<ChatResponseMessage>,
    #[serde(default)]
    finish_reason: Option<String>,
    #[serde(default)]
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct ChatResponseMessage {
    #[serde(default)]
    content: Option<serde_json::Value>,
    #[serde(default)]
    refusal: Option<String>,
}

#[derive(Deserialize, Debug)]
struct ApiError {
    /// Text on Groq (`"rate_limit_exceeded"`), possibly a number on Gemini.
    #[serde(default)]
    code: Option<serde_json::Value>,
    #[serde(default)]
    message: String,
}

impl ApiError {
    fn code(&self) -> Option<u16> {
        match self.code.as_ref()? {
            serde_json::Value::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
            serde_json::Value::String(s) => s.parse().ok(),
            _ => None,
        }
    }

    fn into_error(self, fallback_code: u16) -> AiError {
        let rate_limited =
            self.code.as_ref().and_then(|c| c.as_str()) == Some("rate_limit_exceeded");
        let code = self.code().unwrap_or(fallback_code);
        let detail = preview(&self.message);
        if rate_limited {
            AiError::RateLimited(detail)
        } else {
            AiError::from_code(code, detail)
        }
    }
}

/// Keeps the body short for logs/error text: a raw response can bloat the logs and echo the prompt.
fn preview(body: &str) -> String {
    const MAX_CHARS: usize = 400;
    if body.chars().count() <= MAX_CHARS {
        body.to_string()
    } else {
        format!(
            "{} (cut to {} characters)",
            truncate_chars(body, MAX_CHARS),
            body.chars().count()
        )
    }
}

fn bounded_prompt(prompt: &str, label: &str) -> String {
    let trimmed = prompt.trim();
    if trimmed.chars().count() <= MAX_PROMPT_CHARS {
        trimmed.to_string()
    } else {
        warn!(
            "AI {label} prompt cut from {} to {} characters",
            trimmed.chars().count(),
            MAX_PROMPT_CHARS
        );
        truncate_chars(trimmed, MAX_PROMPT_CHARS)
    }
}

fn quote(text: &str, max_chars: usize) -> String {
    truncate_chars(text.trim(), max_chars)
        .lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Combines the user's message, the reply chain and the replied-to message into a single `user`
/// turn.
fn compose_user_prompt(query: &str, conversation: &Conversation) -> String {
    let mut sections = Vec::new();

    let history: Vec<String> = conversation
        .history
        .iter()
        .filter(|message| !message.text.trim().is_empty())
        .map(|message| {
            format!(
                "{}:\n{}",
                message.speaker,
                quote(&message.text, MAX_HISTORY_CHARS)
            )
        })
        .collect();
    if !history.is_empty() {
        sections.push(format!(
            "[Önceki konuşma, eskiden yeniye]\n{}",
            history.join("\n")
        ));
    }

    let reply_images = conversation.images.iter().filter(|i| i.from_reply).count();
    if let Some(replied) = &conversation.replied {
        let mut section = format!(
            "[Kullanıcının yanıtladığı mesaj · yazan: {}]",
            replied.speaker
        );
        if !replied.text.trim().is_empty() {
            section.push_str(&format!("\n{}", quote(&replied.text, MAX_CONTEXT_CHARS)));
        }
        if reply_images > 0 {
            section.push_str(&format!(
                "\n(Bu mesajdaki {reply_images} görsel isteğe ekli.)"
            ));
        }
        sections.push(section);
    }

    let mut own = format!("[Kullanıcının mesajı]\n{query}");
    let own_images = conversation.images.len() - reply_images;
    if own_images > 0 {
        own.push_str(&format!(
            "\n(Kullanıcının mesajındaki {own_images} görsel isteğe ekli.)"
        ));
    }
    if conversation.skipped_images > 0 {
        own.push_str(&format!(
            "\n({} görsel eklenemedi (boyut, biçim ya da görsel okuyamayan model); görmediğin görseli anlatmaya çalışma.)",
            conversation.skipped_images
        ));
    }

    let prompt = if sections.is_empty() && own_images == 0 && conversation.skipped_images == 0 {
        query.to_string()
    } else {
        sections.push(own);
        sections.join("\n\n")
    };
    bounded_prompt(&prompt, "kullanıcı")
}

/// Adds the safety rules and server emojis to the persona.
fn compose_system_prompt(system_prompt: &str, conversation: &Conversation) -> String {
    let mut prompt = format!(
        "{}{SAFETY_GUARDRAIL}",
        bounded_prompt(system_prompt, "system")
    );
    if !conversation.emojis.is_empty() {
        let list = conversation
            .emojis
            .iter()
            .map(|name| format!(":{name}:"))
            .collect::<Vec<_>>()
            .join(" ");
        prompt.push_str(&format!(
            "\n[SUNUCU EMOJİLERİ]: Bu sunucunun özel emojileri: {list}\nEmoji kullanmak zorunda değilsin; yanıtların çoğu emojisiz olmalı. Yalnızca bir emoji söylediğini gerçekten güçlendiriyorsa ve anlamı bağlama uyuyorsa en fazla bir tane, tam olarak :ad: biçiminde kullan. Listede olmayan özel emoji uydurma; emin değilsen hiç kullanma."
        ));
    }
    prompt
}

/// Without images plain text (widest compatibility), otherwise text first, then the images.
fn user_content(text: &str, images: &[ImageInput]) -> serde_json::Value {
    if images.is_empty() {
        return serde_json::Value::String(text.to_string());
    }
    let mut parts = vec![serde_json::json!({ "type": "text", "text": text })];
    parts.extend(images.iter().map(
        |image| serde_json::json!({ "type": "image_url", "image_url": { "url": image.data_url } }),
    ));
    serde_json::Value::Array(parts)
}

async fn read_bounded_body(mut response: reqwest::Response) -> Result<String, AiError> {
    let too_large = || {
        AiError::Malformed(format!(
            "response exceeds the size limit (at most {MAX_RESPONSE_BYTES} bytes)"
        ))
    };
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(too_large());
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| transport_error(&err))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }

    String::from_utf8(body).map_err(|_| AiError::Malformed("body is not UTF-8".to_string()))
}

fn transport_error(err: &reqwest::Error) -> AiError {
    if err.is_timeout() {
        AiError::Timeout
    } else {
        AiError::Network(format!("{err:?}"))
    }
}

/// Maps old OpenRouter model names (`provider/model:free`, `openrouter/free`) and an empty value to
/// the default Groq model, so old saved settings do not cause a 404.
pub fn normalize_model(raw: &str) -> String {
    let model = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    if model.is_empty() || model.contains(":free") || model.starts_with("openrouter") {
        DEFAULT_MODEL.to_string()
    } else {
        model.to_string()
    }
}

fn json_to_text(value: &serde_json::Value) -> Option<String> {
    let text = match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter_map(|part| match part {
                serde_json::Value::String(s) => Some(s.as_str()),
                // Text parts only: `reasoning`/`thinking` parts are not posted to the channel.
                serde_json::Value::Object(obj)
                    if obj
                        .get("type")
                        .and_then(|t| t.as_str())
                        .is_none_or(|t| t == "text" || t == "output_text") =>
                {
                    obj.get("text").and_then(|t| t.as_str())
                }
                _ => None,
            })
            .collect(),
        serde_json::Value::Object(obj) => return obj.get("text").and_then(json_to_text),
        _ => return None,
    };
    let cleaned = strip_citations(&text);
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Removes the citation marks of Groq's search (`【1†L4-L6】`), which mean nothing in Discord.
fn strip_citations(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('【') {
        out.push_str(&rest[..start]);
        match rest[start..].find('】') {
            Some(end) => rest = &rest[start + end + '】'.len_utf8()..],
            None => return out + &rest[start..],
        }
    }
    out + rest
}

fn extract_reply(body_text: &str) -> Result<String, AiError> {
    let parsed: ChatCompletionResponse = serde_json::from_str(body_text.trim_start())
        .map_err(|e| AiError::Malformed(format!("{e} (body: {})", preview(body_text))))?;

    if let Some(err) = parsed.error {
        return Err(err.into_error(500));
    }

    let choice = parsed
        .choices
        .and_then(|choices| choices.into_iter().next())
        .ok_or(AiError::Empty)?;
    let message = choice.message.as_ref();
    let text = message
        .and_then(|m| m.content.as_ref())
        .and_then(json_to_text);

    // If the provider broke off mid-response, the partial text is not posted.
    if let Some(err) = choice.error {
        return Err(err.into_error(502));
    }
    if choice.finish_reason.as_deref() == Some("error") {
        return Err(AiError::Unavailable(
            "the provider ended the response with an error".to_string(),
        ));
    }

    if let Some(text) = text {
        Ok(truncate_chars(&text, MAX_REPLY_CHARS))
    } else {
        if let Some(refusal) = message.and_then(|m| m.refusal.as_deref())
            && !refusal.trim().is_empty()
        {
            return Ok(truncate_chars(refusal.trim(), MAX_REPLY_CHARS));
        }
        if choice.finish_reason.as_deref() == Some("length") {
            Err(AiError::Truncated)
        } else {
            Err(AiError::Empty)
        }
    }
}

/// Provider to call and its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Provider<'a> {
    groq: bool,
    key: &'a str,
}

impl Provider<'_> {
    fn name(&self) -> &'static str {
        if self.groq { "Groq" } else { "Gemini" }
    }

    fn endpoint(&self) -> &'static str {
        if self.groq {
            GROQ_ENDPOINT
        } else {
            GEMINI_ENDPOINT
        }
    }
}

/// Order of attempts: text goes to Groq first, requests with images to Gemini (Groq's models cannot
/// read images). A provider without a key is skipped.
fn chain<'a>(keys: &Keys<'a>, has_images: bool) -> Vec<Provider<'a>> {
    let groq = keys.groq.map(|key| Provider { groq: true, key });
    let gemini = keys.gemini.map(|key| Provider { groq: false, key });
    let order = if has_images {
        [gemini, groq]
    } else {
        [groq, gemini]
    };
    order.into_iter().flatten().collect()
}

/// One HTTP call: maps the status code and body to a typed error.
async fn send(
    client: &reqwest::Client,
    provider: &Provider<'_>,
    payload: &serde_json::Value,
) -> Result<String, AiError> {
    let response = client
        .post(provider.endpoint())
        .bearer_auth(provider.key.trim())
        .json(payload)
        .timeout(PROVIDER_TIMEOUT)
        .send()
        .await
        .map_err(|err| transport_error(&err))?;

    let status = response.status();
    let body = read_bounded_body(response).await?;
    if status.is_success() {
        return extract_reply(&body);
    }

    // The error body can be `{"error": {...}}` (Groq) or `[{"error": {...}}]` (Gemini); anything
    // else (e.g. an HTML page from a proxy) is classified by status code alone.
    let trimmed = body.trim_start();
    let parsed = serde_json::from_str::<ChatCompletionResponse>(trimmed)
        .ok()
        .and_then(|parsed| parsed.error)
        .or_else(|| {
            serde_json::from_str::<Vec<ChatCompletionResponse>>(trimmed)
                .ok()?
                .into_iter()
                .find_map(|parsed| parsed.error)
        });
    Err(match parsed {
        Some(err) => err.into_error(status.as_u16()),
        None => AiError::from_code(status.as_u16(), preview(&body)),
    })
}

/// Provider-specific request body. It has only one `system` and one `user` message; the user's
/// identity (the `user` field) is never added.
fn build_payload(
    groq: bool,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    images: &[ImageInput],
) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "model": model,
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": user_content(user_prompt, images) },
        ],
        "max_tokens": MAX_COMPLETION_TOKENS,
        "temperature": TEMPERATURE,
        "stream": false,
    });
    if groq {
        // The Groq model searches by itself when it needs current information. Thinking is kept
        // short and out of the response: search rounds use up most of the per-minute token limit.
        payload["tools"] = serde_json::json!([{ "type": "browser_search" }]);
        payload["reasoning_effort"] = "low".into();
        payload["include_reasoning"] = false.into();
    }
    payload
}

/// Produces a sarcastic / witty reply to a user message.
///
/// See [`chain`] for the order; on any error the next provider is tried.
pub async fn query(
    client: &reqwest::Client,
    keys: &Keys<'_>,
    prompt: &ChatPrompt<'_>,
) -> Result<String, AiError> {
    let _permit = AI_IN_FLIGHT
        .clone()
        .try_acquire_owned()
        .map_err(|_| AiError::Busy)?;

    let groq_model = normalize_model(prompt.model);
    if groq_model.chars().count() > MAX_MODEL_CHARS || groq_model.chars().any(char::is_whitespace) {
        return Err(AiError::InvalidModel(preview(&groq_model)));
    }

    let system_prompt = compose_system_prompt(prompt.system_prompt, prompt.conversation);
    let conversation = prompt.conversation;
    let chain = chain(keys, !conversation.images.is_empty());
    if chain.is_empty() {
        return Err(AiError::Auth("no API key is set".to_string()));
    }

    let mut last_error = None;
    for provider in chain {
        // Groq's models cannot read images: the images are removed and the prompt says so,
        // otherwise the model tries to describe an image it never got.
        let (model, conversation) = if provider.groq {
            (groq_model.as_str(), without_images(conversation))
        } else {
            (GEMINI_MODEL, conversation.clone())
        };
        let user_prompt = compose_user_prompt(prompt.user_prompt, &conversation);
        let payload = build_payload(
            provider.groq,
            model,
            &system_prompt,
            &user_prompt,
            &conversation.images,
        );
        info!("Sending {} request (model: {model})...", provider.name());
        match send(client, &provider, &payload).await {
            Ok(reply) => return Ok(reply),
            Err(error) => {
                // Key/model errors must not silently fall back and go unnoticed for weeks.
                if matches!(error, AiError::Auth(_) | AiError::NoProvider(_)) {
                    error!("{} configuration error: {error}", provider.name());
                    // The details are the provider's response and may contain part of the key: they
                    // stay out of the DM.
                    crate::alerts::notify(
                        provider.name(),
                        format!(
                            "{} yapılandırma hatası: API anahtarı ya da model geçersiz. Ayrıntı loglarda.",
                            provider.name()
                        ),
                    );
                } else {
                    warn!("{} request failed: {error}", provider.name());
                }
                last_error = Some(error);
            }
        }
    }
    Err(last_error.unwrap_or(AiError::Empty))
}

/// The context without its images; the removed ones count as "not added".
fn without_images(conversation: &Conversation) -> Conversation {
    Conversation {
        images: Vec::new(),
        skipped_images: conversation.skipped_images + conversation.images.len(),
        ..conversation.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(body: &str) -> String {
        extract_reply(body).unwrap()
    }

    #[test]
    fn test_chat_completion_response_deserialization() {
        let json_str = r#"{
            "model": "google/gemma-4-31b-it:free",
            "choices": [
                {
                    "message": {
                        "content": "Well done, you did it again!"
                    },
                    "finish_reason": "stop"
                }
            ]
        }"#;

        assert_eq!(text(json_str), "Well done, you did it again!");
    }

    /// The model's inner thoughts (`reasoning`) are not posted: if the content is empty the
    /// response counts as empty and the fallback model is used.
    #[test]
    fn null_content_never_leaks_reasoning() {
        let json_str = r#"{
            "choices": [
                {
                    "message": {
                        "content": null,
                        "reasoning": "Short answer: hello."
                    }
                }
            ]
        }"#;

        assert_eq!(extract_reply(json_str), Err(AiError::Empty));
    }

    #[test]
    fn reasoning_that_eats_the_budget_is_reported_as_truncated() {
        let json_str = r#"{
            "choices": [{"message": {"content": ""}, "finish_reason": "length"}]
        }"#;
        assert_eq!(extract_reply(json_str), Err(AiError::Truncated));
    }

    #[test]
    fn test_multipart_content() {
        let json_str = r#"{
            "choices": [
                {
                    "message": {
                        "content": [
                            {"type": "reasoning", "text": "hidden thought"},
                            {"type": "text", "text": "Part 1 "},
                            {"type": "text", "text": "part 2"}
                        ]
                    }
                }
            ]
        }"#;

        assert_eq!(text(json_str), "Part 1 part 2");
    }

    #[test]
    fn refusal_is_shown_when_content_is_missing() {
        let json_str = r#"{
            "choices": [{"message": {"content": null, "refusal": "I cannot do that."}}]
        }"#;
        assert_eq!(text(json_str), "I cannot do that.");
    }

    #[test]
    fn mid_response_provider_error_discards_partial_text() {
        let json_str = r#"{
            "choices": [{
                "message": {"role": "assistant", "content": "partial ans"},
                "finish_reason": "error",
                "error": {"code": 502, "message": "Provider disconnected", "metadata": {"error_type": "provider_unavailable"}}
            }]
        }"#;
        let err = extract_reply(json_str).unwrap_err();
        assert!(matches!(err, AiError::Unavailable(_)), "{err:?}");
    }

    #[test]
    fn top_level_errors_are_typed() {
        let rate = r#"{"error": {"code": "rate_limit_exceeded", "message": "Rate limit reached"}}"#;
        assert!(matches!(extract_reply(rate), Err(AiError::RateLimited(_))));
        let missing = r#"{"error": {"code": "model_not_found", "message": "no such model"}}"#;
        assert!(matches!(
            extract_reply(missing),
            Err(AiError::Unavailable(_))
        ));
        let moderated = r#"{"error": {"code": "403", "message": "flagged"}}"#;
        assert!(matches!(extract_reply(moderated), Err(AiError::Blocked(_))));
    }

    #[test]
    fn leading_whitespace_is_tolerated() {
        // The provider may send whitespace to keep the connection open during long requests.
        let body = "\n\n   {\"choices\": [{\"message\": {\"content\": \"hi\"}}]}";
        assert_eq!(text(body), "hi");
    }

    #[test]
    fn oversized_provider_reply_is_bounded_before_returning() {
        let content = "x".repeat(MAX_REPLY_CHARS + 500);
        let json = serde_json::json!({
            "choices": [{"message": {"content": content}}]
        })
        .to_string();

        assert_eq!(text(&json).chars().count(), MAX_REPLY_CHARS);
    }

    #[test]
    fn oversized_prompt_is_bounded() {
        let prompt = bounded_prompt(&"x".repeat(MAX_PROMPT_CHARS + 1), "test");
        assert_eq!(prompt.chars().count(), MAX_PROMPT_CHARS);
    }

    fn person(speaker: &str, text: &str) -> ContextMessage {
        ContextMessage {
            speaker: speaker.to_string(),
            text: text.to_string(),
        }
    }

    #[test]
    fn plain_question_is_sent_as_is() {
        assert_eq!(compose_user_prompt("hi", &Conversation::default()), "hi");
    }

    #[test]
    fn reply_chain_is_folded_into_a_single_user_turn() {
        let conversation = Conversation {
            history: vec![
                person("Kullanıcı", "first question"),
                person("Sen", "first answer"),
            ],
            replied: Some(person("Kişi A", "Because\nit is.")),
            images: vec![ImageInput {
                data_url: "data:image/webp;base64,AA==".into(),
                from_reply: true,
            }],
            ..Conversation::default()
        };
        let prompt = compose_user_prompt("summarize", &conversation);
        let first = prompt.find("first question").unwrap();
        let replied = prompt.find("> Because\n> it is.").unwrap();
        assert!(first < replied, "the chain must be sorted oldest first");
        assert!(prompt.contains("yazan: Kişi A"));
        assert!(prompt.contains("1 görsel isteğe ekli"));
        assert!(prompt.ends_with("summarize"));
    }

    #[test]
    fn long_context_is_bounded() {
        let conversation = Conversation {
            replied: Some(person("Kişi A", &"a".repeat(MAX_CONTEXT_CHARS * 2))),
            ..Conversation::default()
        };
        let prompt = compose_user_prompt("what does it say?", &conversation);
        assert!(prompt.chars().count() < MAX_CONTEXT_CHARS + 200);
    }

    #[test]
    fn images_become_content_parts_after_the_text() {
        assert_eq!(user_content("text", &[]), serde_json::json!("text"));
        let image = ImageInput {
            data_url: "data:image/webp;base64,AA==".into(),
            from_reply: false,
        };
        let content = user_content("text", &[image]);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(
            content[1]["image_url"]["url"],
            "data:image/webp;base64,AA=="
        );
    }

    #[test]
    fn emojis_are_offered_in_the_system_prompt() {
        let conversation = Conversation {
            emojis: vec!["kekw".into(), "pepe_sad".into()],
            ..Conversation::default()
        };
        let prompt = compose_system_prompt("persona", &conversation);
        assert!(prompt.starts_with("persona"));
        assert!(prompt.contains(":kekw: :pepe_sad:"));
        assert!(!compose_system_prompt("persona", &Conversation::default()).contains("EMOJİ"));
    }

    #[test]
    fn groq_request_enables_search_and_gemini_does_not() {
        let groq = build_payload(true, "m", "s", "u", &[]);
        assert_eq!(
            groq["tools"],
            serde_json::json!([{ "type": "browser_search" }])
        );
        assert_eq!(groq["reasoning_effort"], "low");
        assert_eq!(groq["include_reasoning"], false);
        let gemini = build_payload(false, "m", "s", "u", &[]);
        assert!(gemini.get("tools").is_none() && gemini.get("reasoning_effort").is_none());
        for body in [&groq, &gemini] {
            assert_eq!(body["stream"], false);
            assert_eq!(body["messages"][1]["role"], "user");
            // Least data: the request carries no user identity.
            assert!(body.get("user").is_none());
        }
    }

    #[test]
    fn gemini_error_body_is_an_array() {
        let body =
            r#"[{"error": {"code": 429, "message": "quota", "status": "RESOURCE_EXHAUSTED"}}]"#;
        let parsed: Vec<ChatCompletionResponse> = serde_json::from_str(body).unwrap();
        let err = parsed.into_iter().find_map(|p| p.error).unwrap();
        assert!(matches!(err.into_error(500), AiError::RateLimited(_)));
    }

    #[test]
    fn citations_are_stripped() {
        assert_eq!(
            strip_citations("Dolar 50 TL【1†L4-L6】 oldu."),
            "Dolar 50 TL oldu."
        );
        assert_eq!(strip_citations("a【1†L1】b【2†L2】"), "ab");
        assert_eq!(strip_citations("open【1†L1"), "open【1†L1");
        assert_eq!(
            text(r#"{"choices":[{"message":{"content":"Hello【3†L1-L2】"}}]}"#),
            "Hello"
        );
    }

    #[test]
    fn test_normalize_model() {
        assert_eq!(normalize_model("  "), DEFAULT_MODEL);
        assert_eq!(normalize_model("openai/gpt-oss-20b"), "openai/gpt-oss-20b");
        assert_eq!(normalize_model("\"qwen/qwen3.8-27b\""), "qwen/qwen3.8-27b");
        // Old saved OpenRouter settings return to the default.
        assert_eq!(normalize_model("google/gemma-4-31b-it:free"), DEFAULT_MODEL);
        assert_eq!(normalize_model("openrouter/free"), DEFAULT_MODEL);
    }

    fn keys(groq: bool, gemini: bool) -> Keys<'static> {
        Keys {
            groq: groq.then_some("g"),
            gemini: gemini.then_some("m"),
        }
    }

    fn order(keys: &Keys<'_>, has_images: bool) -> Vec<&'static str> {
        chain(keys, has_images).iter().map(Provider::name).collect()
    }

    #[test]
    fn providers_are_ordered_by_request_kind() {
        assert_eq!(order(&keys(true, true), false), ["Groq", "Gemini"]);
        assert_eq!(order(&keys(true, true), true), ["Gemini", "Groq"]);
        assert_eq!(order(&keys(true, false), true), ["Groq"]);
        assert_eq!(order(&keys(false, true), false), ["Gemini"]);
        assert!(order(&keys(false, false), false).is_empty());
    }

    #[test]
    fn dropped_images_are_not_claimed_as_attached() {
        let conversation = Conversation {
            images: vec![ImageInput {
                data_url: "data:image/webp;base64,AA==".to_string(),
                from_reply: false,
            }],
            ..Conversation::default()
        };
        let text_only = without_images(&conversation);
        assert!(text_only.images.is_empty());
        assert_eq!(text_only.skipped_images, 1);
        let prompt = compose_user_prompt("what is this?", &text_only);
        assert!(!prompt.contains("isteğe ekli") && prompt.contains("1 görsel eklenemedi"));
    }
}
