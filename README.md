# Botgek

[![CI](https://github.com/zoltrons/botgek/actions/workflows/build-release.yml/badge.svg)](https://github.com/zoltrons/botgek/actions/workflows/build-release.yml)
[![Dependency audit](https://github.com/zoltrons/botgek/actions/workflows/quality.yml/badge.svg)](https://github.com/zoltrons/botgek/actions/workflows/quality.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A self-hosted bot that turns social media links shared in Discord into Components V2 cards. Written in Rust.

The code and docs are in English. What the bot shows in Discord (cards, command names, replies) is in Turkish
or English. Server settings are managed in Discord with `/settings`.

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
| Miniflux | Share links; long articles open with a "Read more" button |
| Amazon | Products (`amazon.com.tr`, `amzn.eu`): price, rating, details |
| Trendyol | Products (`trendyol.com/…-p-{id}`) |
| Hepsiburada | Products (`hepsiburada.com/…-p-{SKU}`, `-pm-`) |
| Steam | Games (store, community, SteamDB `/app/{id}`) with price, discount and price history; news and announcements |

## Features

- Turns a link into a single card. If no card can be made, the original message stays as it is.
- Administrators manage modules, role filters and translation per server and channel with `/settings`.
- Cards and replies are in Turkish or English.
- Translates X posts into the server's language or one you choose.
- Sensitive content is a spoiler by default.
- Optional AI chat with Groq (with web search) and Gemini, in the servers the bot operator allows.
- An [MCP server](docs/MCP.md) at `/mcp` for development and debugging.

## Add it to your server

1. Invite the bot with this link. `<APPLICATION_ID>` is the application id of the bot you are adding:

   ```text
   https://discord.com/oauth2/authorize?client_id=<APPLICATION_ID>&scope=bot+applications.commands&permissions=275414903808
   ```

2. The bot posts a setup message. It goes to the system channel, or to the first text channel the bot can write
   in. An administrator presses **Start setup** (Turkish: **Kurulumu başlat**) and chooses language, modules,
   channels, translation, roles and message options.
3. Change these later with `/settings` (Turkish clients: `/ayarlar`). Only members with **Administrator** can use
   it.

| Permission | Why |
| --- | --- |
| View Channel | See the channels where links are posted. |
| Send Messages | Send cards. |
| Send Messages in Threads | Send cards in threads and forum posts. |
| Embed Links | Send shop product cards, which are embeds, and show links. |
| Attach Files | Upload media. |
| Read Message History | Read earlier messages: message commands, `/make-gif`, reply context. |
| Manage Messages | Delete the original message, or hide its link preview when it stays. |
| Manage Webhooks | Send the card with the sharer's name and avatar. |

Without Manage Messages or Manage Webhooks the bot still converts links: originals stay, and cards come from the
bot. Removing the bot from a server deletes that server's settings and Letterboxd follows. See the
[privacy notice](docs/PRIVACY.md).

## Self-hosting

A ready-made image is published in the GitHub Container Registry (`ghcr.io/zoltrons/botgek:latest`, only
`linux/arm64`). `docker-compose.yml` uses it:

```sh
git clone https://github.com/zoltrons/botgek.git
cd botgek
cp .env.example .env
# set DISCORD_TOKEN in .env
docker compose up -d
```

To build from source run `docker compose up -d --build`. Without Docker `cargo run --locked` is enough (needs
Rust 1.89 or newer).

### Discord setup

1. Create an application and bot in the [Discord Developer Portal](https://discord.com/developers/applications).
2. Enable the **Message Content Intent** on the Bot page. It is a privileged intent and the bot needs it to read
   links.
3. Invite the bot as described above.

Discord limits privileged intents for large bots. According to
[Gateway: Privileged Intents](https://docs.discord.com/developers/events/gateway#privileged-intents), verification
is required for apps in 100 or more servers, and an app with more than 10,000 unique users needs a review to keep
privileged intents. Check that page for the current rules.

Environment variables and details: [docs/CONFIGURATION.md](docs/CONFIGURATION.md).

## Commands

Turkish Discord clients see Turkish command names ([table](docs/modules/commands.md#command-names)).

| Command | What it does |
| --- | --- |
| `/convert link:<link>` | Converts the link. Works in DMs too. |
| Right-click a message → Apps → Convert | Converts the link in that message. |
| `/settings` | Settings of the server (administrators). |
| Right-click a message → Apps → Why no card | Tells which rule kept the bot from converting it. |
| `/ignore-me` | Stops or resumes automatic cards for your links. |
| `/help` | What the bot does. |
| `/make-gif link:<link>` | Converts the video of an X post (up to 10 s) to animated WebP and uploads it. |
| `/steam game:<name>` | Searches Steam and sends the game's card. |
| `/steamtop`, `/steamplayers game:<name>` | The 10 most played games; current and peak players of one game. |
| `/letterboxd follow\|unfollow\|list` | Posts new diary entries of Letterboxd accounts to the channel. |
| `/whowatched film:<name>` | Who among the followed accounts watched a film, and their ratings. |
| `/match person:<@user>` | Match card of two people. |
| `/duel rival:<@user>` | Rock paper scissors. |
| `/guess-number` | Number guessing game. |
| `/8ball question:<question>` | Magic 8 ball. |
| `/bomb rival:<@user>` | Wire cutting game. |
| `/reflex` | Reaction speed game. |
| `/fortune` | Coffee fortune. |

Right-clicking a card offers **Apps → Delete** (for the sharer or members with Manage Messages) and
**Apps → Refresh** (for the sharer or the bot owner).

## Documentation

- [Configuration](docs/CONFIGURATION.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Module docs](docs/modules/README.md)
- [Operations](docs/OPERATIONS.md)
- [Development](docs/DEVELOPMENT.md)
- [MCP server](docs/MCP.md)
- [Privacy](docs/PRIVACY.md)

## Credits

- [FxEmbed](https://github.com/FxEmbed/FxEmbed): X data comes from the FxTwitter API.
- [vxTwitter](https://github.com/dylanpdx/BetterTwitFix): fallback data source and GIF conversion.

## Contributing

Use GitHub Issues for bugs and suggestions. Read [CONTRIBUTING.md](CONTRIBUTING.md) before you open a pull
request. Do not report vulnerabilities as issues; follow [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)
