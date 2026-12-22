# AI chat

## Purpose

Produces a short reply through Groq (with web search) and Gemini when the bot is mentioned or one of its chat
messages is replied to. Runs only if `GROQ_API_KEY` or `GEMINI_API_KEY` is set and the effective settings have
the `ai_chat` module on.

## Files

| File | Content |
| --- | --- |
| `src/ai/mod.rs` | Groq/Gemini client: building requests, provider order and fallback, error types. |
| `src/ai/discord.rs` | Context from Discord: replied-to message, reply chain, images, server emojis, pseudonyms. |
| `src/handler.rs` | Trigger rules and budgets (see [handler.md](handler.md)). |

## Input and output

- `ai::discord::gather(...)` collects the context for a `ChatPrompt`: model, system prompt, user prompt and
  conversation context (history, images, emojis).
- `ai::query(client, &Keys, &ChatPrompt) -> Result<String, AiError>`. `Keys` has two optional keys.

## How it works

The AI chat runs only in servers listed in `ai_guilds`, never in DMs.

### Request

- Providers: Groq `https://api.groq.com/openai/v1/chat/completions`, Gemini
  `https://generativelanguage.googleapis.com/v1beta/openai/chat/completions`, both OpenAI-compatible. The body
  has only one `system` and one `user` message. The replied-to message and reply chain are written into the
  user message as context, because some chat templates reject turns that start with `assistant`.
- Order: without images Groq, then Gemini; with images Gemini, then Groq (whose models cannot read images:
  they are removed and the prompt says so). A provider without a key is skipped. On any error (network,
  timeout, 401, 404, 429, 5xx, empty response) the next provider is tried. 401 and 404 are logged with
  `error!` and reported to the owner: because the fallback answers, a broken key or removed model would
  otherwise go unnoticed.
- The Groq request carries `tools: [{"type":"browser_search"}]`: the model searches by itself when it needs
  current information. Searches use most of the per-minute token limit (8000); two searching questions in a
  row can get a 429 and fall back to Gemini. `strip_citations` removes the citation marks (`【1†L4-L6】`).
- The model name (`ai.model`) applies to Groq only and must not contain spaces. An empty value and old
  OpenRouter names (`…:free`, `openrouter/…`) map to `DEFAULT_MODEL`. The Gemini model is fixed
  (`GEMINI_MODEL`). Groq removes models often; a removed one returns 404 and Gemini takes over.
- The error body is `{"error":{...}}` on Groq and `[{"error":{...}}]` on Gemini; both are read.
- Groq gets `reasoning_effort: "low"` and `include_reasoning: false`; `max_tokens` 2048, `temperature` 0.9. An
  empty response with `finish_reason: "length"` or a break in the middle is never posted as partial text.
- Timeout 20 s per provider, so a hanging first one does not block the fallback. The response body is limited
  to 1 MiB, prompt and reply text to 8000 characters.
- At most 2 concurrent requests in the process; beyond that `AiError::Busy`.

### Collecting context (`discord.rs`)

- Replied-to message: at most 1500 characters, including at most 3 embeds of 800 characters each. Before it a
  reply chain of at most 4 messages with 600 characters each.
- Images: at most 3, 3 MiB each. Downloaded only from Discord's domains, as WebP scaled to a longest edge of
  1024 px by the media proxy, and embedded as `data:` addresses. Timeout 8 s.
- At most 60 active server emojis the bot can use go into the system prompt as `:name:`. Such codes in the
  reply become `<:name:id>` before sending; more than two custom emojis in one reply are dropped.

### Privacy

- The request has no `user` field. User ids, names and nicknames never reach the provider: speakers and
  mentions become consistent pseudonyms (`Kullanıcı`, `Kişi A`, ...), role and channel mentions `@rol` and
  `#kanal`. File names are not sent, only the number of attachments.
- Groq does not store prompts by default (it may keep logs for up to 30 days for debugging). Gemini's free
  tier may use prompts for Google's product development; images are sent only if a Gemini key is set.

### Errors

`AiError`: `Busy`, `InvalidModel`, `Network`, `Timeout`, `RateLimited`, `Auth`, `Blocked`, `BadRequest`,
`NoProvider` (model not found), `Unavailable`, and a budget spent on thinking. `handler::ai_error_notice`
picks the user text by type; details go only to the log.

## Invariants

- Credentials, real user names and Discord CDN addresses are never sent to a provider.
- Model output does not reach Discord without `sanitize_mentions`.
- Error texts leak no provider details (`ai_error_notice_never_leaks_provider_details`).
- Replies to the bot's own cards do not trigger the AI.

## When changing

- New context source: pass it through pseudonyms and cut limits in `discord.rs`.
- New error type: update `AiError`, `from_code` and `handler::ai_error_notice` together.
- The default model and system prompt are in `AiSettings`, see [settings.md](settings.md). Prompts are in
  Turkish on purpose.

## Tests

`cargo test --locked ai`.
