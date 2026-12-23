# Privacy notice

This notice is for people who use the public Botgek bot, or are in a server that does. It describes what the code
does. Someone who hosts their own copy is responsible for that copy.

## What the bot processes without storing

The bot receives the messages of the channels it can see. It looks for supported links, mentions and replies to
itself. Message text and attachments are not written to its database. Text you post next to a link can appear on
the card, which is a Discord message. Media from the linked post are downloaded and uploaded to Discord. Role ids
are checked when a server limits a feature to some roles.

## What the bot stores

| Data | Details |
| --- | --- |
| Card records | Card message id, channel id, the id of the user who shared it, the original message id (if that message stayed), the link and the time. Used for delete and refresh permission and to follow edits. The newest 200,000 are kept. |
| Server settings | Language, modules, translation and message options, role ids, channel ids, AI persona text. |
| User language | Your user id and the language of your Discord app, saved when you use a command, button or menu. Used for the language of your cards. |
| Opt-out list | Your user id, if you used `/ignore-me`. Using it again removes the id. |
| Letterboxd follows | Server id, channel id, Letterboxd username and the last diary entry sent. |
| X avatar counters | X usernames, the emoji made from their avatar, whether the account is verified and how often their posts were shared. This is about X accounts, not Discord users. The avatars are stored as emojis of the bot. |

The bot operator can read these records.

## Where data goes

- **Discord**, where cards and replies are posted.
- **The site of the link**, and helper services used to read it. The bot sends the link or post id, not your
  Discord identity. Main hosts:
  - X: `api.fxtwitter.com`, `api.vxtwitter.com`, `api.x.com` (also used for translation and GIFs)
  - Instagram, TikTok (also `tnktok.com`), Reddit, Bluesky, Spotify, Twitch, Kick (also `clkick.com`), Xbox,
    Pixiv, ArtStation, Tumblr (also `tpmblr.com` or the operator's chosen renderer), Facebook, YouTube,
    Letterboxd, Steam, SteamDB
  - A proxy the bot's developer runs on Cloudflare Workers (`datacat`), for Amazon, Trendyol, Hepsiburada,
    Steam, Pixiv and ArtStation pages
  - Other web addresses linked in a post, to show a preview
- **AI providers**, only in servers where the operator has turned AI chat on, and never in DMs. When you mention
  the bot or reply to its chat message, the bot sends the message text, the replied-to messages, up to three
  images and the server's emoji names to Groq and/or Google Gemini. User names and ids are replaced with
  placeholders, but names written in the text are sent as they are. Groq may search the web for the answer. The
  providers' own terms apply to what they keep.

## Logs

The bot keeps its latest 512 log events in memory for the operator. It also writes logs to its process output,
which the hosting system may keep (the provided Docker setup keeps up to three 10 MB files). Logs can contain
links and Discord ids.

## Keeping and deleting

- Deleting a card with **Apps → Delete**, or deleting the original message that the bot is still tracking,
  removes the card's record.
- When the bot is removed from a server, it deletes that server's settings and Letterboxd follows. If the bot is
  offline at that moment, this does not happen.
- Card records and saved user languages are **not** deleted when the bot leaves a server.
- Backups made by the operator can still contain deleted data, including the settings backup made by an upgrade.
- There is no command that deletes your data. Ask the operator.

## Contact

Open an issue at [zoltrons/botgek](https://github.com/zoltrons/botgek/issues). Issues are public, so do not put
personal data in them.
