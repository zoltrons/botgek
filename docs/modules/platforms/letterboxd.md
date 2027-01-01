# Letterboxd

## Purpose

Turns Letterboxd film, review and profile links into Components V2 cards. It also holds the follow feed of
`/letterboxd` and the `/whowatched` query.

## Files

| File | Content |
| --- | --- |
| `builtin/letterboxd.rs` | Fetching, parsing, cards, diary RSS, `/whowatched` card. |
| `src/letterboxd_feed.rs` | Polling the follow feed. |
| `src/commands/letterboxd.rs` | `/letterboxd` and `/whowatched`. |
| `src/store.rs` | `letterboxd_follows`. |

## Input and output

`letterboxd::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>` with a `custom_card`.

## How it works

Data comes from public pages without a key:

| Card | Page | Source | Color |
| --- | --- | --- | --- |
| Film | `/film/{slug}/` | JSON-LD `Movie` (title, poster, director, cast, genre, country, runtime, description, `aggregateRating`). From the HTML: tagline, original title, year, trailer, IMDb and TMDB links. | Green `0x00E054` |
| Review | `/{user}/film/{slug}/` | JSON-LD `Review` (author, rating, text, date). From the HTML: likes, heart, rewatch, watch date, spoiler warning. | Orange `0xFF8000` |
| Profile | `/{user}/` | No JSON-LD. From the HTML: display name, avatar, badge (Pro/Patron/HQ), bio, statistics, location, external links, favorite films, collapsible recent activity. | Blue `0x40BCF4` |

- A review with a spoiler warning has its text behind `||...||`, joined into one paragraph and cut at
  `SPOILER_LIMIT` (280) with a "Read more" link.
- The review/diary card is a single section: `**Name** watched|reviewed`, linked film title (`###`), day linked
  to the entry (without the year if it is the current one) + stars + rewatch + heart, poster beside it; the
  text follows after a divider. The badge logo sits beside the name. "Open review/entry" and "Open film" are
  right below the card (`CustomCard::buttons`).
- A custom poster chosen by the user (`preferredAlternativePosterId`) is resolved from the entry page.
- On a film card the details are one block: original title, director, cast (`MAX_CAST` = 3), then
  genre/runtime/country. The description is limited to `SYNOPSIS_LIMIT` (1500) characters, of which
  `PREVIEW_CHARS` (500) are visible and the rest is collapsible.
- `boxd.it` short links are resolved; the final address identifies the target even if the response is blocked.
- Cloudflare answers 403 to ordinary User-Agents on profile and numbered review pages. Discord's link bot
  identifier is exempt, so the bot uses it with its own name appended (`LETTERBOXD_USER_AGENT`).
- If a review page is still unreadable the card falls back to the film card with a linked note about whose
  review it is.

### Follow feed

`/letterboxd follow` follows accounts in the current channel (`follow`/`unfollow` take at most 10 comma-separated
names or profile links; `liste` shows all follows of the server grouped by channel). The commands work only in
server channels where the bot is a member and need Manage Server by default. Existing entries are not sent:
the newest id becomes the starting point. At most 50 follows per server (`MAX_FOLLOWS_PER_GUILD`).

- New entries arrive as classic (v1) embeds (`review_embed_message`), because the square accessory of a V2
  card crops the poster. Without text the entry reads "izledi". There are no buttons: the day links to the
  entry, the title to the film.
- The source is `/{user}/rss/` (`diary`). Items have the guids `letterboxd-review-{id}` and
  `letterboxd-watch-{id}`; shared lists are skipped. For avatar and custom poster the page of an entry about
  to be sent is read too (`DiaryEntry::message`); if it is unreadable the embed goes out without the avatar
  and with the RSS poster.
- An entry is new if its id is greater than the channel's `last_entry`. At most 5 entries per channel and
  round, oldest first. Progress is written after every send, before the next request.
- Rate: one request at a time, at least 1 s apart; each account at most once per 30 s. RSS is `no-store` and
  has no rate limit headers; no 429 was seen at ~2.3 requests/s. On 429/403/503 the gap doubles (at most 60
  s), on success it halves.
- If Discord rejects a send, pending entries are skipped, and on a 404 (channel deleted) the follow is
  removed. After a temporary error the rest is tried in the next round. An unknown outcome is not sent again.
  Messages use `allowed_mentions: {parse: []}`.

### Who watched it (`/whowatched film:`)

Public, server only: lists who among the accounts followed by any channel of the server
(`store::letterboxd_guild_users`) watched a film, with ratings, hearts and average. There is no cache; each
query asks account by account (about 20-30 s for 50 accounts).

- Film: a link is canonicalized by the preview parser (`parse_message`), `boxd.it` resolved; a name uses the
  first result of `/s/search/films/{name}/` (`find_film`). No request goes to another domain.
- One query at a time for the whole bot (`WHO_WATCHED_LOCK`). On 403/429/503 it stops and the remaining
  accounts count as unreadable: if the shared IP gets blocked, previews and the follow feed stop too.
- A 404 on `/{user}/film/{slug}/` means not watched. With several entries that page shows the oldest, so
  `/diary/` is read too (newest first): the rating from the newest rated entry, the heart from the newest
  entry (`latest_diary_viewing`). If the diary returns 403/429/503 the account counts as unreadable; if it is
  empty the main page's entry is used.
- The response is a V2 card (`who_watched_card`). The list is cut at 3800 characters with "… and N more".
  The footer counts the watchers and unreadable accounts.

## Invariants

- Discord's link bot identifier and the bot's name are sent together. Mind the 403 risk when changing the
  User-Agent.
- Text is escaped and spoilers stay hidden.
- If you change the emoji constants (`Emoji`), check that the emoji exists in Discord.

## When changing

HTML parsing is fragile. Test new fields with fixtures from real pages. The three card types are separate
branches; run the tests of all of them.

## Tests

`cargo test --locked letterboxd`.
