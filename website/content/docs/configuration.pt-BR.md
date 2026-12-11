+++
title = "Configuração"
description = "Cada configuração do cronchk.toml, as variáveis de ambiente e os limites de cada organização."
weight = 3
+++

## O arquivo de configuração

O engine lê o `cronchk.toml` da pasta atual. A opção `--config` ou a variável de ambiente `CRONCHK_CONFIG` informa outro caminho. Se nenhum caminho é informado e o `cronchk.toml` não existe, as variáveis de ambiente precisam informar todas as configurações obrigatórias. Execute `cronchk check-config` para verificar a configuração. Ele mostra cada erro.

| Configuração | Padrão | Significado |
| --- | --- | --- |
| `database_url` | obrigatória | A URL do Postgres. |
| `listen` | `0.0.0.0:8080` | O endereço e a porta do servidor HTTP. |
| `public_url` | obrigatória | A URL pública da instalação. Os alertas a usam nos links. |
| `api_url` | a `public_url` | A URL pública da API de ping, quando um proxy reverso a serve em outro host que o webapp (como `https://api.cronchk.com`). A página de chaves de API e o painel vazio a mostram: ela é a URL do servidor do `cronchk.sh init` (`CRONCHK_URL`). O caminho da API de ping continua `/api/v1/ping`. |
| `watchdog_url` | não definida | A URL que o engine chama a cada minuto enquanto o checker está em dia: um serviço de heartbeat (`GET`), ou a URL de ping de outra instalação do cronchk com a chave no caminho (`https://<instalação>/api/v1/ping/ck_…`), que recebe o início de uma nova execução e o sucesso da execução anterior, do job `cronchk <host da public_url>`. Veja o [guia do watchdog](@/docs/watchdog.pt-BR.md). |
| `signup` | `invite_only` | `open`: qualquer pessoa pode se cadastrar. `invite_only`: só pessoas com convite podem se cadastrar. O operador cria o primeiro usuário com `cronchk create-user`. Leia a [nota sobre o cadastro aberto](@/docs/install.pt-BR.md#cadastro-aberto) antes de usar `open`. |
| `terms_url` | não definida | Os termos de uso da instalação. Quando definida, as páginas de cadastro e de convite dizem que a pessoa os aceita, e o rodapé de cada página tem o link. |
| `privacy_url` | não definida | A política de privacidade da instalação, mostrada como `terms_url`. |
| `rate_limit_per_second` | `20` | O limite de pings para cada chave de API, e para todas as chaves de uma organização juntas, de 1 a 10000. |
| `check_interval_seconds` | `5` | O tempo entre dois ciclos do checker, de 1 a 10. |
| `trusted_proxies` | `[]` | Endereços IP ou redes de proxies reversos. Só esses proxies podem informar o endereço do cliente em `X-Forwarded-For` e o id da requisição em `X-Request-Id`. |
| `metrics_listen` | não definida (desligado) | O endereço e a porta do listener de métricas, por exemplo `127.0.0.1:9464`. Ele não pode usar a porta de `listen` no mesmo endereço (`0.0.0.0` vale como cada endereço IPv4, `::` como cada endereço). Veja [Metrics](https://github.com/bbcoimbra/cronchk-oss#metrics), no README (em inglês). |
| `metrics_token` | não definida | O bearer token de `/metrics`: 32 caracteres ASCII visíveis ou mais, sem espaços. Precisa de `metrics_listen`. É um segredo: use `metrics_token_env` para mantê-lo fora do arquivo. |
| `log_format` | `text` | O formato das linhas de log no stderr: `text` ou `json`. Veja [Logs](https://github.com/bbcoimbra/cronchk-oss#logs), no README (em inglês). |
| `log_level` | `info` | O filtro de log na sintaxe do `RUST_LOG`, por exemplo `info,tower_http=warn`. O `RUST_LOG` vale quando está definido. |
| `allowed_providers` | cada provedor configurado | Os provedores que as organizações podem usar nos canais, como `["telegram", "email"]`. Cada nome precisa de uma tabela `[providers.<nome>]`. Uma lista vazia é um erro. |
| `allowed_email_domains` | `[]` (qualquer domínio) | Os domínios dos destinatários de e-mail, como `["example.com"]`. Só o próprio domínio vale: `example.com` não permite `ops.example.com`. Escreva cada domínio que você permite. |
| `max_jobs_per_organization` | `1000` | O máximo de jobs de uma organização, de 1 a 100000. Veja [Limites de cada organização](#limites-de-cada-organizacao). |
| `max_open_runs_per_job` | `100` | O máximo de execuções abertas de um job, de 1 a 10000. |
| `max_channels_per_organization` | `50` | O máximo de canais de uma organização, de 1 a 1000. |
| `max_deliveries_per_organization_per_day` | `5000` | O máximo de entregas que os alertas de uma organização gravam em 24 horas, de 1 a 100000. |
| `retention_days` | `90` | A tarefa de retenção exclui execuções fechadas, alertas e entregas mais antigos que este número de dias, de 1 a 3650. |
| `provider_check_interval_minutes` | `60` | O tempo entre duas verificações das configurações de cada provedor, de 1 a 10080 (uma semana). A primeira verificação roda no início. Uma mudança de `ok` para falha registra uma linha WARN; a volta registra uma linha INFO. |
| `[providers.<nome>]` | não definida | As configurações de um provedor de notificação. |

Uma variável de ambiente `CRONCHK_<CONFIGURAÇÃO>` substitui uma configuração de primeiro nível do arquivo, por exemplo `CRONCHK_DATABASE_URL`. Para `trusted_proxies`, `allowed_providers` e `allowed_email_domains`, separe os valores com vírgulas. Um valor vazio desliga `watchdog_url` e `metrics_listen`, e limpa `trusted_proxies`, `allowed_email_domains` e `metrics_token`. Um `CRONCHK_METRICS_LISTEN` vazio desliga o listener de métricas também quando o arquivo tem `metrics_token`: então o token não é usado. Para as outras configurações, um valor vazio não tem efeito. As configurações de provedores vêm só do arquivo.

Para manter um segredo fora do arquivo, adicione `_env` ao nome da configuração e informe o nome de uma variável de ambiente. Isso também funciona nas tabelas de provedores:

```toml
database_url_env = "CRONCHK_DB"

[providers.telegram]
bot_token_env = "CRONCHK_TELEGRAM_TOKEN"
```

## Limites de cada organização

Uma organização, ou uma chave de API vazada, não pode esgotar a instalação. Estas configurações definem os limites de cada organização:

| Configuração | Padrão | Acima do limite |
| --- | --- | --- |
| `max_jobs_per_organization` | 1000 | Um ping de um job novo recebe 429. Os pings dos jobs que existem continuam funcionando. |
| `max_open_runs_per_job` | 100 | Um início que abre uma nova execução recebe 429. Um sucesso ou uma falha fecha as execuções abertas; a página do job pode removê-las. |
| `max_channels_per_organization` | 50 | A página de canais recusa um canal novo. |
| `max_deliveries_per_organization_per_day` | 5000 | Um alerta cujas entregas passariam do limite nas últimas 24 horas não recebe nenhuma entrega. O registro de alertas mostra que a organização atingiu o limite diário de entregas. Um teste de canal que passaria do limite não é enviado. |
| `rate_limit_per_second` | 20 | Os pings de todas as chaves de uma organização juntas também têm este limite (429). Uma chave que envia no limite esgota o limite da organização: revogue uma chave que inunda a instalação. |

Uma organização pode ter no máximo 100 chaves de API ativas. Cada entrega que um alerta grava conta para o limite diário, também uma entrega que o dispatcher recusa depois (por exemplo para um destinatário que não confirmou). Quando uma organização atinge o limite diário de entregas, o engine registra o evento de segurança `organization_limit_reached` no máximo uma vez por hora para cada organização. O engine verifica cada limite na transação que adiciona a linha, então duas requisições ao mesmo tempo não conseguem passar juntas de um limite. Os limites de taxa contam em cada instância; os outros limites contam no banco de dados.

O dispatcher envia as entregas devidas em rodízio entre as organizações: uma organização com muitas entregas em andamento espera as outras. Assim uma organização com muito tráfego não atrasa os alarmes das outras organizações.

A tarefa de retenção roda uma vez por hora em cada instância (a primeira vez um minuto depois do início). Ela exclui, em lotes de 1.000 linhas:

- alertas mais antigos que `retention_days`, com as entregas deles. Um alerta com uma entrega pendente fica, e também um alerta de uma execução que fica;
- execuções que fecharam (e cujo incidente fechou) há mais de `retention_days`. Execuções abertas e execuções com falha com um incidente aberto ficam. Para cada job, a execução fechada mais nova que não foi removida fica, para que o job mantenha o status e a última execução;
- confirmações de destinatários que não foram confirmadas e cuja mensagem venceu há mais de `retention_days`, e confirmações de destinatários que nenhum canal da organização tem há `retention_days`.
