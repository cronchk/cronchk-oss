+++
title = "Instalação"
description = "Instale o cronchk com o Docker Compose, a imagem de contêiner ou o binário, e prepare-o para uso."
weight = 1
+++

Este guia instala o cronchk em um servidor e o prepara para uso: o engine, o banco de dados, um proxy reverso com TLS, os provedores de notificação, o watchdog, os backups e as atualizações. A página de [configuração](@/docs/configuration.pt-BR.md) lista cada configuração.

Há três formas de instalar o engine:

| Forma | Use quando |
| --- | --- |
| [Docker Compose](#instalar-com-docker-compose) | Você quer o engine e o Postgres em um servidor. É a forma mais fácil. |
| [Imagem de contêiner](#instalar-com-a-imagem-de-conteiner) | Você tem um servidor Postgres ou usa um orquestrador. |
| [Binário](#instalar-o-binario) | Você não quer contêineres. O engine roda como serviço do systemd. |

## Antes de começar

- **Um servidor.** Uma instância do engine com 1 CPU e 1 GiB de memória recebe cerca de 1.800 pings por segundo e 100.000 jobs (veja [o teste de capacidade](https://github.com/bbcoimbra/cronchk-oss/blob/main/docs/capacity.md), em inglês). Linux em x86_64 ou arm64.
- **Um nome DNS e TLS.** O engine fala HTTP sem TLS. Coloque um proxy reverso com TLS na frente dele, como Caddy ou nginx. Os exemplos usam `cronchk.example.com`.
- **Postgres 16 ou mais novo.** O Docker Compose inicia o Postgres para você.
- **Pelo menos uma conta de provedor:** um bot do Telegram ou uma conta SMTP. Use dois provedores, para que os alertas cheguem mesmo quando um provedor parar.
- **Um watchdog:** outra instalação do cronchk ou um serviço de heartbeat. Ele envia um alarme quando esta instalação para. Veja o [guia do watchdog](@/docs/watchdog.pt-BR.md).

Cada versão tem um binário para cada plataforma, um arquivo `SHA256SUMS` e a imagem de contêiner `cronchk:<versão>`. Até a primeira versão pública, gere esses arquivos com `make release` (veja [Release builds](https://github.com/bbcoimbra/cronchk-oss#release-builds), no README (em inglês)), ou gere a imagem a partir do repositório com o Docker Compose.

## Escolher o modo de cadastro

`signup` define quem pode criar uma conta:

- `invite_only` (o padrão): você cria o primeiro usuário com `cronchk create-user`. As outras pessoas precisam de um convite de uma organização.
- `open`: qualquer pessoa pode criar uma conta e uma organização.

Use `invite_only` sempre que puder. Leia esta nota antes de usar `open`.

### Cadastro aberto

Com `signup = "open"`, qualquer pessoa pode criar uma conta e uma organização. Os provedores da instalação (a conta SMTP e o bot do Telegram) então enviam mensagens para destinatários que qualquer usuário escolhe. Uma pessoa pode usar a instalação para enviar mensagens indesejadas. Denúncias de spam podem bloquear o seu domínio de e-mail. Com `signup = "open"`:

- Defina `allowed_providers` com os provedores que as organizações podem usar, e `allowed_email_domains` com os domínios de e-mail que podem receber alertas. Só o próprio domínio vale: `example.com` não permite `ops.example.com`.
- Um destinatário de e-mail recebe os alertas de uma organização só depois de confirmar. Quando um administrador adiciona o destinatário a um canal, o engine envia a ele um e-mail com um link: a pessoa abre o link e clica em "Confirmar". Um link vale por 7 dias. Uma confirmação vale só para uma organização. Até a confirmação, o dispatcher não envia nada ao destinatário, e o registro de alertas mostra "the receiver is not confirmed" (em inglês). Destinatários do Telegram não precisam confirmar: um bot só escreve em chats que o adicionaram.
- As mensagens de confirmação têm limites: 20 por hora para cada organização, e 5 por dia para cada destinatário (somando todas as organizações).
- Quando uma instalação que já tem canais muda para `signup = "open"`, os destinatários de e-mail não recebem alertas até confirmar. Um administrador envia as mensagens pela página de canais.
- O teste de provedor na página de configurações envia e-mail só para um destinatário que confirmou.
- Os envios de teste têm um limite de 10 por hora para cada organização, e 5 por minuto para cada usuário.

Uma pessoa ainda pode criar muitas contas e organizações. Os limites de cada organização ([Limites de cada organização](@/docs/configuration.pt-BR.md#limites-de-cada-organizacao)) impedem que uma organização esgote a instalação.

## Instalar com Docker Compose

O repositório tem um `docker-compose.yml` com o engine e o Postgres 16. A porta do engine fica em `127.0.0.1:8080` do host. O Postgres não tem porta publicada.

1. Instale o Docker com o plugin Compose.
2. Obtenha os arquivos. Para gerar a imagem a partir do código, clone o repositório do engine e o catálogo de provedores em `providers/` ([Development](https://github.com/bbcoimbra/cronchk-oss#development), no README (em inglês)). Para usar uma imagem de versão, você precisa só de `docker-compose.yml` e `cronchk.toml.example`.
3. Escreva o arquivo `.env` ao lado do `docker-compose.yml`:

   ```sh
   POSTGRES_PASSWORD=<saída de: openssl rand -hex 32>
   CRONCHK_PUBLIC_URL=https://cronchk.example.com
   CRONCHK_CONFIG_FILE=./cronchk.toml
   # Só com uma imagem de versão:
   # CRONCHK_IMAGE=cronchk:<versão>
   ```

   A senha entra na URL do banco de dados do engine: use só letras e dígitos. O Postgres lê a senha só no primeiro início com um volume vazio.

4. Copie `cronchk.toml.example` para `cronchk.toml`, e defina o modo de cadastro, os [provedores](#configurar-os-provedores) e os limites. Cada configuração do exemplo é um comentário com o valor padrão. O engine roda como o usuário 65532, então ele precisa ler o arquivo: `chmod 644 cronchk.toml`. Não coloque segredos nesse arquivo.
5. Coloque os segredos no arquivo `engine.env` ao lado do `docker-compose.yml`, um `NOME=valor` por linha, e dê ao arquivo o modo 600. O engine recebe cada variável desse arquivo. Use as configurações `_env` no `cronchk.toml` para lê-las, por exemplo `bot_token_env = "CRONCHK_TELEGRAM_TOKEN"`.
6. Verifique a configuração e inicie:

   ```sh
   docker compose build engine                       # não com uma imagem de versão
   docker compose run --rm --no-deps engine check-config
   docker compose up --detach --wait                 # com uma imagem de versão: adicione --no-build
   ```

   O engine aplica as migrações do banco de dados no início. A verificação de saúde dele é `cronchk healthcheck`.

7. Crie o primeiro usuário e a organização dele:

   ```sh
   docker compose exec engine /cronchk create-user --email ana@example.com --name "Ana" --organization "Acme" --language pt-BR
   ```

   O comando pede a senha duas vezes. Ele mostra o slug da nova organização.

8. Coloque o [proxy reverso com TLS](#colocar-um-proxy-reverso-com-tls-na-frente) na frente do engine, e continue com [os primeiros passos](#primeiros-passos).

`docker compose exec engine /cronchk status` mostra as filas e os atrasos da instalação. O listener de métricas fica em `engine:9464` na rede do Compose, sem porta publicada ([Metrics](https://github.com/bbcoimbra/cronchk-oss#metrics), no README (em inglês)).

## Instalar com a imagem de contêiner

A imagem tem um binário estático (`/cronchk`) e os certificados de CA. Ela não tem shell nem curl. Ela roda como o usuário 65532, escuta na porta 8080 e executa `serve` por padrão.

1. Crie o banco de dados e o usuário dele (veja [O banco de dados](#o-banco-de-dados)).
2. Escreva `/etc/cronchk/cronchk.toml` (modo 644, sem segredos) e `/etc/cronchk/engine.env` (modo 600) com os segredos, por exemplo:

   ```sh
   CRONCHK_DATABASE_URL=postgres://cronchk:<senha>@db.example.net:5432/cronchk?sslmode=verify-full
   CRONCHK_PUBLIC_URL=https://cronchk.example.com
   CRONCHK_TELEGRAM_TOKEN=<token>
   ```

3. Verifique a configuração e inicie o engine:

   ```sh
   docker run --rm --env-file /etc/cronchk/engine.env \
     -v /etc/cronchk/cronchk.toml:/etc/cronchk/cronchk.toml:ro -e CRONCHK_CONFIG=/etc/cronchk/cronchk.toml \
     cronchk:<versão> check-config
   docker run --detach --name cronchk --restart unless-stopped --stop-timeout 30 \
     --env-file /etc/cronchk/engine.env \
     -v /etc/cronchk/cronchk.toml:/etc/cronchk/cronchk.toml:ro -e CRONCHK_CONFIG=/etc/cronchk/cronchk.toml \
     -p 127.0.0.1:8080:8080 \
     cronchk:<versão>
   ```

   A imagem não tem shell, então uma verificação de saúde precisa usar a forma exec, como `["CMD", "/cronchk", "healthcheck"]` no Docker Compose. `docker run --health-cmd` usa um shell e não funciona com esta imagem.

4. Crie o primeiro usuário: `docker exec -it cronchk /cronchk create-user --email ana@example.com --name "Ana" --organization "Acme" --language pt-BR`.

No Kubernetes, use `GET /livez` como liveness probe e `GET /readyz` como readiness probe, e dê ao pod um termination grace period de 30 s. Não use `/readyz` como liveness probe: uma queda do banco de dados reiniciaria todas as instâncias.

## Instalar o binário

Os binários de Linux são estáticos: não precisam de bibliotecas. Os exemplos usam x86_64; em arm64, use o arquivo `aarch64`.

1. Verifique e instale o binário:

   ```sh
   sha256sum --check --ignore-missing SHA256SUMS
   sudo install -m 755 cronchk-<versão>-x86_64-unknown-linux-musl /usr/local/bin/cronchk
   cronchk --version
   ```

2. Crie um usuário de sistema e a pasta de configuração:

   ```sh
   sudo useradd --system --home-dir /nonexistent --shell /usr/sbin/nologin cronchk
   sudo install -d -m 755 /etc/cronchk
   sudo install -m 644 cronchk.toml.example /etc/cronchk/cronchk.toml
   sudo install -m 600 /dev/null /etc/cronchk/engine.env
   ```

   Defina `database_url`, `public_url`, o modo de cadastro e os provedores. Coloque os segredos em `/etc/cronchk/engine.env` (um `NOME=valor` por linha, como na instalação com a imagem), e leia-os com as configurações `_env` ou com as variáveis `CRONCHK_<CONFIGURAÇÃO>`. Mantenha `listen = "127.0.0.1:8080"` quando o proxy estiver no mesmo host.

3. Escreva o arquivo de serviço `/etc/systemd/system/cronchk.service`:

   ```ini
   [Unit]
   Description=cronchk heartbeat monitor
   Wants=network-online.target
   After=network-online.target postgresql.service

   [Service]
   User=cronchk
   Group=cronchk
   Environment=CRONCHK_CONFIG=/etc/cronchk/cronchk.toml
   EnvironmentFile=/etc/cronchk/engine.env
   ExecStart=/usr/local/bin/cronchk serve
   Restart=on-failure
   RestartSec=5
   TimeoutStopSec=30
   LimitNOFILE=8192
   NoNewPrivileges=true
   ProtectSystem=strict
   ProtectHome=true
   PrivateTmp=true

   [Install]
   WantedBy=multi-user.target
   ```

   O systemd lê o `engine.env` como root, então o arquivo pode ficar com o modo 600. O engine para em no máximo 30 s depois do SIGTERM. Ele precisa de mais de 1.024 arquivos abertos.

4. Execute os outros comandos com o ambiente do serviço. Este alias executa o `cronchk` como o usuário do serviço, com o `engine.env`:

   ```sh
   alias cronchk-admin='sudo systemd-run --quiet --pty --collect --uid=cronchk --property=EnvironmentFile=/etc/cronchk/engine.env /usr/local/bin/cronchk --config /etc/cronchk/cronchk.toml'
   cronchk-admin check-config
   ```

5. Inicie o serviço e crie o primeiro usuário:

   ```sh
   sudo systemctl daemon-reload
   sudo systemctl enable --now cronchk
   journalctl -u cronchk -f     # a linha `starting` mostra as configurações
   cronchk-admin create-user --email ana@example.com --name "Ana" --organization "Acme" --language pt-BR
   ```

## O banco de dados

O cronchk precisa do Postgres 16 ou mais novo. Crie um usuário e um banco de dados para ele:

```sql
CREATE USER cronchk PASSWORD '<senha>';
CREATE DATABASE cronchk OWNER cronchk;
```

- O engine aplica as migrações no início (`cronchk serve`), ou com `cronchk migrate`. Duas instâncias podem fazer isso ao mesmo tempo: um advisory lock as coloca em sequência.
- Cada instância do engine usa no máximo 21 conexões: um pool de 20, e uma para as estatísticas da instalação.
- Duas ou mais instâncias do engine podem usar o mesmo banco de dados. Elas dividem o trabalho: cada job é verificado por uma instância de cada vez.
- Quando o Postgres está em outro host, use TLS com verificação do certificado: adicione `?sslmode=verify-full` à `database_url`, e `&sslrootcert=/caminho/ca.pem` quando o certificado do servidor vem de uma CA privada. Sem um modo, a conexão tenta TLS sem verificar o certificado e pode voltar para texto aberto.

## Colocar um proxy reverso com TLS na frente

O engine fala HTTP/1.1 sem TLS. Coloque um proxy reverso na frente dele, e defina `trusted_proxies` com o endereço do proxy como o engine o vê:

- o proxy está no mesmo host e o engine escuta em `127.0.0.1`: `trusted_proxies = ["127.0.0.1"]`;
- Docker Compose com um proxy no host: o gateway da rede do Compose (`docker network inspect cronchk_default`, campo `Gateway`);
- um contêiner de proxy no mesmo projeto do Compose: o endereço desse contêiner na rede.

Só um proxy confiável pode informar o endereço do cliente (`X-Forwarded-For`) e o id da requisição (`X-Request-Id`). Os limites do login e da API de ping usam o endereço do cliente: sem `trusted_proxies`, todos os clientes dividem um limite, e o engine registra um aviso no log. O proxy precisa substituir um cabeçalho `X-Request-Id` que o cliente envia.

Caddy (ele obtém e renova o certificado sozinho):

```caddy
cronchk.example.com {
	reverse_proxy 127.0.0.1:8080 {
		header_up X-Request-Id {http.request.uuid}
	}
}
```

nginx:

```nginx
upstream cronchk {
    server 127.0.0.1:8080;
    keepalive 16;
    keepalive_timeout 20s;    # menos que os 30 s do engine
}

server {
    listen 443 ssl;
    http2 on;
    server_name cronchk.example.com;
    ssl_certificate     /etc/letsencrypt/live/cronchk.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/cronchk.example.com/privkey.pem;

    location / {
        proxy_pass http://cronchk;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Request-Id $request_id;
    }
}
```

`public_url` precisa ser o endereço que as pessoas usam, com `https`. Os alertas usam esse endereço nos links, e o cookie de sessão é `Secure` só com `https`. Com uma URL pública `http` em um host que não é local, o engine registra um aviso no início.

## Primeiros passos

1. Abra `https://cronchk.example.com/login` e entre com o primeiro usuário.
2. Crie uma chave de API na página de chaves de API da organização. A página mostra a chave completa só uma vez.
3. Envie um ping a partir de um host de jobs:

   ```sh
   curl -fsS -m 10 --retry 3 -H "Authorization: Bearer $CRONCHK_KEY" \
     -d '{"job":"nightly-backup","expected_duration":"15m"}' https://cronchk.example.com/api/v1/ping
   ```

   Para jobs reais, use o `cronchk.sh` ([cronchk.sh](@/docs/cronchk-sh.pt-BR.md)): ele envia o início e o resultado de um comando.

4. Adicione um canal na página de canais: um nome, um provedor e os destinatários dele. Envie um teste para o canal. O registro de alertas mostra o resultado.
5. Convide as outras pessoas pela página de membros.

## Configurar os provedores

Adicione pelo menos um provedor ao `cronchk.toml`, e guarde o segredo dele no `engine.env`. A página de [provedores](@/docs/providers.pt-BR.md) tem os passos para Telegram e e-mail.

## Configurar o watchdog

O watchdog é o principal sinal de que a instalação parou. Defina `watchdog_url` com outra instalação do cronchk ou com um serviço de heartbeat. O [guia do watchdog](@/docs/watchdog.pt-BR.md) tem os passos.

## Logs, saúde e métricas

- **Logs.** O engine escreve o log no stderr (Docker: `docker compose logs engine`; systemd: `journalctl -u cronchk`). `log_format = "json"` gera um objeto JSON por linha. O engine registra uma linha para cada requisição no nível INFO: uma instalação com muito tráfego pode descartar essas linhas com `log_level = "info,tower_http=warn"`. Mantenha o target `security` em INFO para os eventos de segurança ([Headers and logs](https://github.com/bbcoimbra/cronchk-oss#headers-and-logs), no README (em inglês)). Não use TRACE para outros crates (por exemplo `RUST_LOG=trace`): os crates de HTTP então escrevem dados brutos do protocolo, que podem conter chaves de API e senhas. O log do próprio engine nunca tem um segredo, um destinatário ou o conteúdo de um ping.
- **Uma entrega que falhou.** Uma linha de log do dispatcher tem `delivery_id`, mas não o destinatário. Para encontrar o destinatário, leia o banco de dados:

  ```sql
  SELECT d.provider, d.receiver, d.last_error, d.attempts FROM deliveries d WHERE d.id = <delivery_id>;
  ```

- **Saúde.** `GET /livez` (o processo) e `GET /readyz` (o processo e o banco de dados). Veja [Health endpoints](https://github.com/bbcoimbra/cronchk-oss#health-endpoints), no README (em inglês).
- **Métricas.** Defina `metrics_listen` (e `metrics_token`) para o Prometheus. Não publique a porta. Veja [Metrics](https://github.com/bbcoimbra/cronchk-oss#metrics), no README (em inglês).
- **Status.** `cronchk status` mostra as filas e os atrasos do checker e do dispatcher, a partir do banco de dados.

## Backup e restauração

O banco de dados guarda todos os dados: usuários, organizações, jobs, execuções, canais e alertas. Guarde também uma cópia do `cronchk.toml`, do `.env` e do `engine.env` (ou dos segredos deles) em um lugar seguro.

Faça backup todo dia com o `pg_dump`, e guarde os arquivos em outra máquina. Com o Docker Compose:

```sh
docker compose exec -T postgres pg_dump -U cronchk -d cronchk --format=custom > cronchk-$(date +%F).dump
```

Com outro Postgres, execute `pg_dump --format=custom` com a URL do banco de dados. O dump é consistente: o engine pode rodar durante o backup.

Para restaurar, pare o engine, restaure o dump no banco de dados vazio, e inicie o engine de novo. Com o Docker Compose:

```sh
docker compose stop engine
docker compose exec -T postgres dropdb -U cronchk cronchk
docker compose exec -T postgres createdb -U cronchk cronchk
docker compose exec -T postgres pg_restore -U cronchk -d cronchk --no-owner < cronchk-2026-12-10.dump
docker compose start engine
```

Teste uma restauração de tempos em tempos, por exemplo em um segundo projeto do Compose. Depois de uma restauração, as execuções que estavam abertas no momento do dump continuam: uma execução cujo prazo passou fica Atrasada no próximo ciclo do checker.

## Pedidos dos usuários

O engine não envia e-mail para uma senha esquecida, e o webapp não tem página para excluir uma conta. Atenda esses pedidos pela linha de comando: `docker compose exec engine /cronchk …` com o Docker Compose, ou o alias `cronchk-admin` da instalação do binário.

- **Uma senha esquecida:** `cronchk reset-password --email ana@example.com`. Ele pede a nova senha duas vezes, e fecha cada sessão do usuário. Passe a nova senha para a pessoa de forma segura.
- **A exclusão de uma organização:** `cronchk delete-organization --slug acme`. Ele exclui todos os dados da organização: jobs, execuções, alertas, canais, chaves de API, membros e convites. Os usuários ficam.
- **A exclusão de um usuário:** `cronchk delete-user --email ana@example.com`. Ele exclui o usuário, as sessões e as participações. Ele recusa o último proprietário de uma organização: exclua essa organização antes, ou torne outro membro proprietário.

Cada comando de exclusão mostra o que exclui, e pede que você digite o slug ou o endereço de e-mail de novo. Um backup ainda pode ter os dados até o backup vencer: diga isso na sua política de privacidade.

## Atualização

1. Leia as notas da nova versão.
2. Faça backup do banco de dados.
3. Mude a versão:
   - Docker Compose a partir do código: `git pull` no repositório do engine e em `providers/`, depois `docker compose up --detach --build --wait`.
   - Docker Compose com uma imagem de versão: mude `CRONCHK_IMAGE` no `.env`, depois `docker compose up --detach --no-build --wait`.
   - Imagem de contêiner: inicie um novo contêiner com a nova imagem.
   - Binário: instale o novo binário, depois `sudo systemctl restart cronchk`.
4. O engine aplica as novas migrações no início. Com mais de uma instância, execute `cronchk migrate` uma vez antes, depois reinicie as instâncias uma de cada vez.

Uma versão mais antiga não inicia em um banco de dados que uma versão mais nova mudou. Para voltar, restaure o backup de antes da atualização.
