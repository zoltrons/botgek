# X (Twitter)

## Purpose

Turns an X post, its first-level quote, media, metrics and community note into a `BuiltinPost`, optionally
translated with X's own translation.

## Files

| File | Content |
| --- | --- |
| `builtin/twitter.rs` | Sources, parallel fetching, merging, link preview, sources for `/make-gif`. |
| `builtin/avatar_emoji.rs` | Uploads the avatars of author and quoted author as application emojis; the card writes `<:xav_…:id>` before the name. |
| `builtin/translate.rs` | Only decides which posts are translated, and the translation note. No network. |
| `builtin/twitter/tests.rs` | Table-driven tests with virtual time (`start_paused`). |

## Input and output

- `twitter::fetch(client, &ParsedPost, &EngineSettings) -> Result<Fetched, String>`
- `Fetched { post: BuiltinPost, cacheable: bool }`; `cacheable` is `false` for an incomplete result.
- Helpers: `find_tweet_url(text)`, `gif_sources_for(client, url)`.

## How it works

| Source | Endpoint | Role |
| --- | --- | --- |
| FxTwitter | `api.fxtwitter.com` | Main source. Full text, media, quote, metrics with views, community note, translation. |
| vxTwitter | `api.vxtwitter.com` | The only fallback, data only. No views and no verified mark; a post over 280 characters is cut at its first late link. `/convert source:vxTwitter` makes it the main source (FxTwitter is then the fallback). |
| X itself | `api.x.com` | Completes the Vx data before the card is sent (`official.rs`). A guest token; a login only for Grok. |

Flow (`fetch`, `first_data`, `fx_once`):

1. FxTwitter and vxTwitter are requested in **parallel**. Each tweet gets a **single** Fx request (`fx_once`):
   the language endpoint (such as `/tr`, a superset of the plain response) if translation is on, otherwise the
   plain one. It runs in its own task and its response is shared by tweet id and language for `FX_SHARE_TTL`
   (15 s); errors are not shared. Even if the card goes out with Vx data, enrichment waits for the same
   response.
2. If Fx does not answer within `PRIMARY_PATIENCE` (150 ms) or fails, the Vx data carry the card and the
   result is not cached.
3. After the card is sent `enrich` fills in the missing translation and the gaps of Vx (views, bookmarks, poll, community note,
   cut-off text; `complete_from_fx`) from the same Fx response (`FX_TIMEOUT` 8 s). The card is edited only if
   something visible changes.
4. The translation is only X's own (Grok). Posts in the target language or
   in a `translation_skip` language (default `en`) are not translated.
5. Without any data after 3 s (`FETCH_FIRST_DATA_BUDGET`) the conversion is abandoned and the original message
   stays.
6. If the post has no media but an external link, `enrich` adds a link preview (`LINK_PREVIEW_TIMEOUT` 2 s;
   title 180, description 400 characters) through `safe_http` ([preview.md](../preview.md)).
7. For a reply `reply_to` gets the username and link of the parent (from Fx, Vx, or X's own data). The
   leading `@user` list of the main post's text is dropped as on X (`hide_reply_mentions`, also for a late
   translation), but kept in quotes, in texts made only of mentions and in uses like `@name's`. Before
   sending, `fetch` tries to fill the parent post once directly from X (`official::fetch_plain`, at most
   `PARENT_INLINE_WAIT` 500 ms, plus `official::translate_one` when `X_AUTH_TOKEN` is set and the parent
   needs translation) so reply cards go out complete without an "(edited)" mark. Only a reply to
   the author's own tweet is marked `thread_lookup`. If the parent was not ready in time or still needs
   translation, `enrich` falls
   back to FxTwitter (or tries X first only when `reply_to` was just discovered from Fx and auto-translate
   is off) alongside the
   thread position (`/2/thread`, `ENRICH_TIMEOUT` 4 s); if a request fails the mark stays on and the next
   share tries again.

The private thread reader caches up to 256 ID lists for five minutes. It checks that the selected
post belongs to the list before fetching it. The select menu shows up to 25 nearby posts.
Poll results use the sum of the option counts. Refresh reads Fx directly for the clicking user.
Voting takes place on X. Malformed poll options do not invalidate the rest of the post.

Only the first quote level is fetched. `strip_trailing_media_links` removes trailing `t.co` / `pic.x.com`
media links.

### Translation decision (`translate.rs`)

Undetermined languages (`und`, `zxx`, `mul`, ...) count as unknown. The card gets a note in its language:
`Translated from Japanese`, or in Turkish with vowel harmony (`Japonca'dan çevrildi`). Names come from a table.

### X's own data (`official.rs`)

Requested next to Vx, at most 800 ms: links of long posts, verified mark, views, community note, reply target
and the same fields of the quote (`complete_from_x`). Also used directly (without translation) to fetch the
replied-to parent post inline before sending (up to 500 ms) and during `enrich` when `reply_to` was only
discovered from FxTwitter.

With `X_AUTH_TOKEN` a post or quote that needs a translation is read once more with the login, at most 700 ms:
only then does X add the Grok translation it has ready (~300 ms; limit 500 per window). In tests it was ready
for Spanish, Portuguese and Japanese posts and never for English and Turkish ones. Without it, the Grok
translation of the shared Fx request is added with an edit. No other translation service is used.

Do not request a new translation from X (`/2/grok/translation.json`): X writes one only once, answers every other
request for it, also Fx's, with "Unknown translation error" meanwhile, and keeps the error for minutes if the
request is cut off.

The account is used only for Grok. After 401, 403 or 429 it is left alone for 30 minutes (`LOGIN_BACKOFF`); for
401 and 403 the owner gets a DM. A text with one endlessly repeated letter is not a translation, from X or Fx
(`LONGEST_RUN`): the card keeps the original.

These are private endpoints of the x.com web client and can change without notice. On any failure the card
goes out with the plain Vx data and enrichment fills the gaps from Fx. The guest token is kept for 2 hours
and dropped after a failed request. Telemetry: `http.xapi`.

### Verified mark

Vx does not send it, and X's own data can be missing. Every Fx response stores the mark of the post's and
quotes' accounts in SQLite (`avatar_shares.verified`), and a card made from plain Vx data reads it from
there (`apply_known_badges`, at most 100 ms). If Fx supplies a missing verified mark during enrichment,
the card is updated with it.

### Avatar emojis (`avatar_emoji.rs`)

- A missing avatar is uploaded in the background; the card waits for it until at most 1 s after its start
  (`AVATAR_DEADLINE`, metric `phase.avatar_wait`). If it is late the card goes out without it and is **not
  edited** for it; the emoji is ready for the next share.
- Name `xav_<profile image id>`, from `/profile_images/<number>/`. An avatar without an id does not become an
  emoji.
- Uploads run one at a time; a queued one waits at most 30 s. A permanent error is not retried for 10 min.
- At most 1500 `xav_` emojis: those of the 100 most shared accounts are never deleted (counter in SQLite
  `avatar_shares`), otherwise the oldest goes first. `preload` reads existing emojis at startup.
- No avatar on a hidden (sensitive) card.

## Invariants

- X data comes from FxTwitter; vxTwitter is the fallback, or the main source through `/convert source:`.
- An incomplete result is not cached.
- The quote chain has a single level.
- Only X's own translation is used.

## When changing

- New budget: a constant at the top of `twitter.rs` and the table in [ARCHITECTURE.md](../../ARCHITECTURE.md).
- New language name: `LANGUAGE_NAMES`, and extend the vowel harmony test.
- Source endpoints: `Source::get`; conversion: `fx_to_post`, `vx_to_post`.

## Tests

`cargo test --locked twitter`, `cargo test --locked translate`, `cargo test --locked avatar_emoji`.
