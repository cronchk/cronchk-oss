+++
title = "Provedores"
description = "Configure Telegram e e-mail (SMTP)."
weight = 2
+++

Cada provedor tem uma tabela `[providers.<nome>]` no fim do `cronchk.toml`. Guarde cada segredo no `engine.env` e leia-o com uma configuração que termina em `_env`. Execute `cronchk check-config` depois de cada mudança: ele verifica as configurações, mas não se conecta ao provedor. No início, e a cada `provider_check_interval_minutes`, o engine testa as configurações de cada provedor. A página de configurações mostra o resultado, e envia uma mensagem de teste para um destinatário que você escreve.

## Telegram

1. No Telegram, envie `/newbot` para o [@BotFather](https://t.me/BotFather). Informe um nome e um nome de usuário. O BotFather dá o token do bot.
2. Configure o provedor:

   ```toml
   [providers.telegram]
   bot_token_env = "CRONCHK_TELEGRAM_TOKEN"
   ```

   e adicione `CRONCHK_TELEGRAM_TOKEN=<token>` ao `engine.env`.

3. Os destinatários são IDs de chat ou nomes de canais públicos:
   - Um grupo: adicione o bot ao grupo, e envie `/start@<nome de usuário do bot>` no grupo. Depois abra `https://api.telegram.org/bot<token>/getUpdates` e leia `chat.id` (um número negativo como `-1001234567890`). Não compartilhe essa URL: ela contém o token.
   - Um canal público: torne o bot administrador do canal, e use o nome do canal, como `@ops_alerts`.
   - Uma pessoa: a pessoa envia `/start` para o bot primeiro. Depois use o ID do chat que aparece no `getUpdates`.

## E-mail (SMTP)

1. Obtenha uma conta SMTP. Configure SPF e DKIM para o domínio do endereço remetente, para que os alertas não caiam no spam.
2. Configure o provedor:

   ```toml
   [providers.email]
   smtp_host = "smtp.example.com"
   smtp_port = 587
   tls = "starttls"            # "tls" para a porta 465; "none" só para um relay local
   username = "cronchk@example.com"
   password_env = "CRONCHK_SMTP_PASSWORD"
   from = "cronchk <cronchk@example.com>"
   ```

   e adicione `CRONCHK_SMTP_PASSWORD=<senha>` ao `engine.env`.

3. Os destinatários são endereços de e-mail. Com `signup = "open"`, defina `allowed_email_domains`, e cada endereço confirma primeiro com um link.
