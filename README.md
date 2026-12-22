# Botgek

[![CI](https://github.com/zoltrons/botgek/actions/workflows/build-release.yml/badge.svg)](https://github.com/zoltrons/botgek/actions/workflows/build-release.yml)
[![Dependency audit](https://github.com/zoltrons/botgek/actions/workflows/quality.yml/badge.svg)](https://github.com/zoltrons/botgek/actions/workflows/quality.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A self-hosted bot that turns social media links shared in Discord into Components V2 cards. Written in Rust.

The code, docs and admin panel are in English. What the bot shows in Discord (cards, command names, replies) is
in Turkish.

## Supported platforms

| Platform | Links |
| --- | --- |
| X (Twitter) | Posts, quotes, media |
| Instagram | Posts, Reels |
| Reddit | Posts, videos, comments |
| Bluesky | Posts |
| TikTok | Videos, photos |
| Spotify | Tracks, albums, playlists, artists, podcasts |
| Twitch | Clips |
| Kick | Clips |
| Xbox | Game clips |
| Pixiv | Artworks |
| ArtStation | Artworks with all images |
| Tumblr | Posts |
| Facebook | Posts, videos, reels |
| YouTube | Shorts, community posts |
| Letterboxd | Films, reviews, profiles |
| Miniflux | Share links; long articles open with a "Devamını oku" (read more) button |
| Amazon | Products (`amazon.com.tr`, `amzn.eu`): price, rating, details |
| Trendyol | Products (`trendyol.com/…-p-{id}`) |
| Hepsiburada | Products (`hepsiburada.com/…-p-{SKU}`, `-pm-`) |
| Steam | Games (store, community, SteamDB `/app/{id}`) with price, discount and price history; news and announcements |

## Features

- Turns a link into a single card. If no card can be made, the original message stays as it is.
- Modules, role filters and translation are managed per server and channel in a web panel.
- Translates X posts into the language you choose.
- Sensitive content is a spoiler by default.
- Optional AI chat with Groq (with web search) and Gemini.
- An [MCP server](docs/MCP.md) at `/mcp` for development and debugging.

## Installation

A ready-made image is published in the GitHub Container Registry (`ghcr.io/zoltrons/botgek:latest`, only
`linux/arm64`). `docker-compose.yml` uses it:

```sh
git clone https://github.com/zoltrons/botgek.git
cd botgek
cp .env.example .env
# set DISCORD_TOKEN and ADMIN_TOKEN in .env
docker compose up -d
```

To build from source run `docker compose up -d --build`. Without Docker `cargo run --locked` is enough (needs
Rust 1.89 or newer).

The panel opens at `http://127.0.0.1:3000`. `openssl rand -hex 32` generates a token.

### Discord setup

1. Create an application and bot in the [Discord Developer Portal](https://discord.com/developers/applications).
2. Enable the Message Content Intent on the Bot page.
3. Invite the bot with these permissions: Send Messages, Send Messages in Threads, Embed Links, Attach Files,
   Read Message History. Add Manage Messages if it should delete original messages, and Manage Webhooks if it
   should send through webhooks.
4. The invite link needs the `applications.commands` scope.

Environment variables and details: [docs/CONFIGURATION.md](docs/CONFIGURATION.md).

## Commands

| Command | What it does |
| --- | --- |
| `/dönüştür link:<link>` | Converts the link. Works in DMs too. |
| Right-click a message → Apps → Dönüştür | Converts the link in that message. |
| `/gif-yap link:<link>` | Converts the video of an X post (up to 10 s) to animated WebP and uploads it. |
| `/steam oyun:<name>` | Searches Steam and sends the game's card. |
| `/steamtop`, `/steamoyuncu oyun:<name>` | The 10 most played games; current and peak players of one game. |
| `/letterboxd takip\|bırak\|liste` | Posts new diary entries of Letterboxd accounts to the channel. |
| `/kimizledi film:<name>` | Who among the followed accounts watched a film, and their ratings. |
| `/uyum kişi:<@user>` | Match card of two people. |
| `/düello rakip:<@user>` | Rock paper scissors. |
| `/sayı-tahmini` | Number guessing game. |
| `/8top soru:<question>` | Magic 8 ball. |
| `/bomba rakip:<@user>` | Wire cutting game. |
| `/refleks` | Reaction speed game. |
| `/fal` | Coffee fortune. |

Right-clicking a card offers **Apps → Sil** (delete; for the sharer or members with Manage Messages) and
**Apps → Yenile** (refresh; for the sharer or the bot owner).

## Documentation

- [Configuration](docs/CONFIGURATION.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Module docs](docs/modules/README.md)
- [Operations](docs/OPERATIONS.md)
- [Development](docs/DEVELOPMENT.md)
- [MCP server](docs/MCP.md)

## Credits

- [FxEmbed](https://github.com/FxEmbed/FxEmbed): X data comes from the FxTwitter API.
- [vxTwitter](https://github.com/dylanpdx/BetterTwitFix): fallback data source and GIF conversion.

## Contributing

Use GitHub Issues for bugs and suggestions. Read [CONTRIBUTING.md](CONTRIBUTING.md) before you open a pull
request. Do not report vulnerabilities as issues; follow [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)
