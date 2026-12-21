# EpicFreeGames

Check out the website for more information about the bot:  
https://epicfreegames.net

## What is this?

This repo contains the source code for the EpicFreeGames Discord bot.

The backend is a single Rust binary in `src/` with three roles (`web`, `discord-handler`, `webhook-sender`) that can run together or separately:

- Discord interactions, commands, and rate-limited API client
- Webhook and legacy channel broadcast senders
- Server-rendered admin dashboard built with [Topcoat](https://crates.io/crates/topcoat)
- Static homepage built with [Astro](https://astro.build/) in `site/`
- [PostgreSQL](https://www.postgresql.org/) for storage and coordination

Localization is done using [Crowdin](https://crowdin.com/project/epicfreegames).  
[![Crowdin](https://badges.crowdin.net/epicfreegames/localized.svg)](https://crowdin.com/project/epicfreegames)

If you have any problems, suggestions or questions about the bot, feel free to [join the support server on Discord](https://epicfreegames.net/discord) and let us know!

## Development

With Nix:

```sh
nix develop
make devi
make check
```

## Invite the bot

https://epicfreegames.net/invite

## Contributors

- [@veeti-k](https://github.com/veeti-k) - Took over the project in late 2021
- [@NoahEmmenegger](https://github.com/NoahEmmenegger) - Started the project in 2020
