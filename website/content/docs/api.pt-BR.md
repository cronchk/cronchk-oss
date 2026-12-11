+++
title = "API de ping"
description = "Envie pings com o curl ou com qualquer cliente HTTP: o endpoint, os campos do corpo e as respostas."
weight = 5
+++

## O endpoint

Cada instalação tem um endpoint, no próprio host (`$CRONCHK_URL` abaixo). Uma chave de API de uma organização assina cada ping. Crie a chave na página de chaves de API da organização: ela é `ck_` e 40 caracteres, e a instalação guarda só um hash dela.

- `POST /api/v1/ping` com o cabeçalho `Authorization: Bearer ck_…`. Use esta forma quando puder.
- `POST /api/v1/ping/ck_…`, para ferramentas que não conseguem definir um cabeçalho. A chave fica então na URL, então mantenha essas URLs fora dos logs.

O corpo é JSON, com no máximo 16 KB, com qualquer `Content-Type`, então um `curl -d` simples funciona:

```sh
curl -fsS -m 10 --retry 3 -H "Authorization: Bearer $CRONCHK_KEY" \
  -d '{"job":"nightly-backup","expected_duration":"15m"}' "$CRONCHK_URL/api/v1/ping"
```

## Os campos do corpo

| Campo | Tipo | Obrigatório | Significado |
| --- | --- | --- | --- |
| `job` | texto, de 1 a 100 caracteres | sim | O nome do job, único na organização. O primeiro ping de um nome cria o job. `script` é um apelido. |
| `event` | `start`, `success` ou `fail` | não (padrão `start`) | O que aconteceu. |
| `expected_duration` | segundos como número, ou texto como `90s`, `15m`, `1h30m`, `2d` | para `start` | De 5 segundos a 35 dias. O prazo da execução é o horário do início mais esta duração e a tolerância. |
| `grace` | uma duração | não (padrão 0) | Tempo extra antes de a execução ficar atrasada. 35 dias ou menos. |
| `run_id` | texto, de 1 a 100 caracteres | não | O nome da execução: ele liga o `success` ou o `fail` ao início. Sem `run_id`, o engine cria um para um início; um sucesso então fecha cada execução aberta do job, e uma falha fecha a mais nova. Um início não pode usar um nome que começa com `auto-`: o engine cria esses nomes. |
| `host` | texto, até 255 caracteres | não | A máquina ou o pod. |
| `tags` | uma lista de textos | não | Até 10 tags, cada uma com 1 a 50 caracteres. |
| `message` | texto | não | Texto livre, como o fim de um erro. O engine guarda os primeiros 1.000 caracteres. |
| `exit_code` | inteiro | não | O código de saída do processo. |
| `metadata` | um objeto JSON | não | Outros valores, mostrados na execução. O engine adiciona os campos que não conhece. 4 KB ou menos em JSON. |

Uma execução fica atrasada quando o prazo passa sem um sucesso. Um sucesso fecha a própria execução e cada execução aberta anterior do job. Um início nunca fecha outra execução, então as execuções de um job podem se sobrepor. Envie um `run_id` em cada início: então um início repetido (por exemplo depois de um timeout) não muda nada. O `cronchk.sh` sempre envia um.

## As respostas

| Status | Significado |
| --- | --- |
| 202 | O engine registrou o ping. O corpo informa `job`, `run_id`, `status` (o estado da execução) e `deadline`. |
| 400 | O corpo não é um ping válido. `error` informa cada problema. |
| 401 | Sem chave de API, ou uma chave inválida ou revogada, ou uma chave de uma organização excluída. |
| 413 | O corpo tem mais de 16 KB. |
| 429 | A chave, ou todas as chaves da organização juntas, enviou mais pings por segundo que o limite, ou o cliente enviou chaves desconhecidas demais em um segundo: espere um segundo. Ou um limite da organização impede o ping: o limite de jobs (um ping de um job novo), ou o limite de execuções abertas do job (um início de uma nova execução). Então `error` informa o limite e `Retry-After` é 60. |
| 503 | O servidor está ocupado, ou a requisição levou mais de 30 segundos. Envie o ping de novo. |

Um exemplo de resposta 202:

```json
{"ok": true, "job": "nightly-backup", "run_id": "1765335600-4242", "status": "running", "deadline": "2026-12-10T03:15:00Z"}
```

O servidor pode registrar um ping e mesmo assim responder 503, por exemplo depois de um timeout. Com um `run_id`, um ping que você envia de novo não causa problema.

## Um job só com o curl

O `cronchk.sh` atende a maioria dos jobs. Só com o curl, um início e o fim dele ficam assim:

```bash
RUN="$(date +%s)-$$"
ping() {
  curl -fsS -m 10 --retry 3 -H "Authorization: Bearer $CRONCHK_KEY" \
    -d "$1" "$CRONCHK_URL/api/v1/ping" >/dev/null
}
ping '{"job":"nightly-backup","expected_duration":"15m","run_id":"'"$RUN"'"}'
if /opt/backup.sh; then
  ping '{"job":"nightly-backup","event":"success","run_id":"'"$RUN"'"}'
else
  ping '{"job":"nightly-backup","event":"fail","run_id":"'"$RUN"'","exit_code":'"$?"'}'
fi
```

## Notas

- Cada instância guarda uma chave confirmada na memória por 30 segundos, então uma chave revogada pode funcionar por até 30 segundos a mais em outras instâncias.
- Atrás de um proxy reverso, defina `trusted_proxies`, para que os limites usem o endereço do cliente do `X-Forwarded-For`. Se você não definir, todos os clientes atrás do proxy dividem um limite, e o engine registra um aviso. Um cliente IPv6 conta pela rede /64 dele.
- O limite de taxa padrão é de 20 pings por segundo para cada chave, e para todas as chaves de uma organização juntas (`rate_limit_per_second`, veja [Configuração](@/docs/configuration.pt-BR.md)).
