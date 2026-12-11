+++
title = "Providers"
description = "Set up Telegram and email (SMTP)."
weight = 2
+++

Each provider has a table `[providers.<name>]` at the end of `cronchk.toml`. Keep each secret in `engine.env` and read it with a setting that ends in `_env`. Run `cronchk check-config` after each change: it checks the settings, but it does not connect to the provider. At the start, and each `provider_check_interval_minutes`, the engine tests the settings of each provider. The settings page shows the result, and sends a test message to a receiver that you write.

## Telegram

1. In Telegram, send `/newbot` to [@BotFather](https://t.me/BotFather). Give a name and a user name. BotFather gives you the bot token.
2. Configure the provider:

   ```toml
   [providers.telegram]
   bot_token_env = "CRONCHK_TELEGRAM_TOKEN"
   ```

   and add `CRONCHK_TELEGRAM_TOKEN=<token>` to `engine.env`.

3. Receivers are chat IDs or public channel names:
   - A group: add the bot to the group, and send `/start@<bot user name>` in the group. Then open `https://api.telegram.org/bot<token>/getUpdates` and read `chat.id` (a negative number such as `-1001234567890`). Do not share this URL: it holds the token.
   - A public channel: make the bot an admin of the channel, and use the channel name, such as `@ops_alerts`.
   - A person: the person sends `/start` to the bot first. Then use the chat ID from `getUpdates`.

## Email (SMTP)

1. Get an SMTP account. Set SPF and DKIM for the domain of the sender address, so that the alerts do not go to spam.
2. Configure the provider:

   ```toml
   [providers.email]
   smtp_host = "smtp.example.com"
   smtp_port = 587
   tls = "starttls"            # "tls" for port 465; "none" only for a local relay
   username = "cronchk@example.com"
   password_env = "CRONCHK_SMTP_PASSWORD"
   from = "cronchk <cronchk@example.com>"
   ```

   and add `CRONCHK_SMTP_PASSWORD=<password>` to `engine.env`.

3. Receivers are email addresses. With `signup = "open"`, set `allowed_email_domains`, and each address confirms with a link first.
