# Steam

## Purpose

Turns Steam app links (`store.steampowered.com`, `steamcommunity.com`, `steamdb.info` `/app/{id}`) and the
game picked in `/steam` into a game card, and news/announcement links into a news card.

## Files

| File | Content |
| --- | --- |
| `builtin/steam.rs` | Fetching, buyer information (lowest price, discounts in the last 12 months), card, store search. |
| `builtin/steam_players.rs` | Cards of `/steamtop` and `/steamplayers`. |
| `builtin/steam_news.rs` | News/announcement card: event data, BBCode → markdown, excerpt. |
| `commands/steam.rs` | `/steam game:` (autocomplete + conversion), `/steamtop`, `/steamplayers game:`. |

## Input and output

`steam::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`: `CustomCard` (V2). `post.text` holds the
history lines for a game (empty without a history) and the whole body for news. `steam::search(client, term)`
searches the store.

## How it works

### Game card

- The parser reduces all three domains to `https://store.steampowered.com/app/{id}/`.
- Three requests in parallel, for the Turkish store (`TR`, US dollars), with texts in the card's language:
  - `IStoreBrowseService/GetItems` (no key): name, description, developer, release, platform, Steam Deck,
    review summary, images, current price, end of the discount. If it fails there is no card.
  - `IStoreService/GetTagList`: tag names, once per process and language. Content warning tags (nudity, sexual content,
    gore, violence) stay out of the genre line.
  - `ISteamUserStats/GetNumberOfCurrentPlayers`: players right now.
- Thumbnail: `hero_capsule` (374×448, the closest to a square, which V2 crops to), otherwise
  `library_capsule_2x` / `library_capsule` / `main_capsule`.
- Price history: SteamDB `api/GetPriceHistory/?appid=&cc=tr` through the datacat proxy (SteamDB answers direct
  requests with 403), only for games with a price. The anonymous history covers ~2 years, so the card says
  "past 2 years" and never claims all time.
  - SteamDB blocks the proxy at times, and datacat then queues a request for **up to 60 s** for its browser
    quota. The request is therefore made once (every retry uses the same shared quota), with a 75 s timeout,
    in a background task (one per game, `IN_FLIGHT`). A shorter timeout would cut it off and waste the quota.
  - The card waits at most 2.5 s for the history. If it is late the card goes out without it and **the same
    message is edited** when it arrives (`steam::needs_enrichment` / `steam::enrich`).
  - A successful history is cached for 3 h, a failure for 10 min. If the cached history is stale Steam's
    current price is appended.
- Closed, the card shows only what helps to decide: title, dimmed details (developer · release · Early
  access), rating line, description (240 characters, otherwise up to a sentence end near 160), `#` price and
  the discount line. Price history opens separately from game details, which show review count, genres (at most 3),
  platform and Steam Deck. Below: "Open on Steam" + "SteamDB". A free game shows `# Free`; an unreleased one
  has no price section but "Release: …".

### News and announcements

- Links: `store.steampowered.com/news/app/{id}/view/{event}` and
  `steamcommunity.com/games/{id}/announcements/detail/{announcement}`, without the query.
- `store.steampowered.com/events/ajaxgetpartnerevent/?appid=&event_gid=|announcement_gid=&lang_list=` (no
  key) returns the card's language first (Turkish or English), then the other (`language_order`).
- Card: `##` plain title, `-#` details (game · type · date), cover (`jsondata.localized_capsule_image`,
  otherwise the first image in the body), the first ~400 characters and the rest under "Show more",
  "Open on Steam" + "Game page". A body over 3200 characters ends with "Read more" (`rtext:` +
  `steam_news::compact_path`), which opens pages as on Reddit.
- Types: 12 patch notes, 13 update, 14 major update, 28 news, anything else announcement.
- BBCode: headings become bold lines; `[b]/[i]/[u]/[strike]`, `[url]`, `[list]/[*]` and `[spoiler]` are
  converted; images, videos and tables skipped; unknown bracketed text stays; plain text is escaped.

### Commands

- `/steam`: from 2 characters on, autocomplete returns at most 10 store results (2.2 s budget) with the value
  `app:{id}`. Text typed without picking one is searched and the first result used; a pasted Steam link opens
  directly. The card takes the same path as `/convert` (`commands::convert_for_command`). Autocomplete skips
  hooks and logs.
- `/steamtop`: top 10 of `ISteamChartsService/GetGamesByConcurrentPlayers` (official, no key) with current
  players and `peak_in_game` (the 24-hour peak).
- `/steamplayers game:`: current count from Steam, 24-hour and all-time peak from SteamDB `/app/{id}/charts/`
  (datacat, `x-render: off`). One request per game runs in the background for up to 75 s; the command waits at
  most 20 s. Results and failures are cached for 10 min. Without SteamDB the card has only the current count.
  The page also has peaks of the same name for Twitch viewers: only the two items after "players right now"
  are read.

## When changing

Steam's API fields are read in `read_item`, SteamDB's format in `read_history`; the test samples are shortened
from real responses. After a change to the card's look run `live_steam_cards` with `STEAM_OUT=<folder>` and
inspect the JSON.

## Tests

`cargo test --locked steam`. Network: `cargo test --locked live_steam -- --ignored`.
