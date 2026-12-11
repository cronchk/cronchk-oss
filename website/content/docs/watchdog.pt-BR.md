+++
title = "Watchdog"
description = "Receba um alarme quando a própria instalação para: vigie-a com outra instalação do cronchk ou com um serviço de heartbeat."
weight = 7
+++

O cronchk envia um alarme quando um job não informa sucesso a tempo. Mas uma instalação parada não envia nenhum alarme: o silêncio dela parece igual a "todos os jobs estão bem". O watchdog transforma esse silêncio em um alarme. Ele é o principal sinal de que uma instalação parou. Configure um para cada instalação.

## Como o watchdog funciona

Com `watchdog_url`, cada instância do engine envia um ping para essa URL a cada minuto, enquanto o checker funciona:

- O engine envia o ping só quando o último ciclo do checker terminou há menos de 30 segundos. Então os pings também param quando o checker trava, ou quando o banco de dados não responde.
- O primeiro ping vem um minuto depois do início.
- Cada instância envia pings. Com duas ou mais instâncias no mesmo banco de dados, os pings param só quando todas as instâncias param de enviar.
- O destino da URL envia o alarme quando os pings param. O próprio engine nunca envia esse alarme: uma instalação quebrada não consegue avisar que está quebrada.

A URL pode ser de dois tipos:

| Destino | URL | O que o engine envia a cada minuto |
| --- | --- | --- |
| [Outra instalação do cronchk](#vigiar-com-outra-instalacao-do-cronchk) | A API de ping com a chave no caminho: `https://<outra instalação>/api/v1/ping/ck_…` | `POST` do início de uma nova execução com duração esperada de 5 minutos, depois `POST` de um sucesso da execução da rodada anterior |
| [Um serviço de heartbeat](#vigiar-com-um-servico-de-heartbeat) | Qualquer outra URL | `GET` na URL |

A URL contém um segredo (uma chave de API ou um token). Mantenha a URL fora do `cronchk.toml`: defina a variável `CRONCHK_WATCHDOG_URL` (por exemplo no `engine.env`), ou use `watchdog_url_env`. O engine nunca escreve a URL no log: a linha `starting` mostra só o host, e a linha `watchdog started` mostra o tipo (`cronchk` ou `heartbeat`).

Cada rodada registra o resultado no log. Uma rodada que falhou registra uma linha WARN `the watchdog ping failed` com o erro (sem a URL). Uma rodada com um ciclo do checker antigo registra uma linha WARN `the checker is not current: the watchdog did not ping`. A métrica `cronchk_watchdog_turns_total` conta as rodadas por resultado: `pinged`, `skipped` ou `failed`.

## Vigiar com outra instalação do cronchk

Uma segunda instalação do cronchk pode vigiar esta. Duas instalações também podem vigiar uma à outra: coloque-as em máquinas diferentes e, se possível, em redes diferentes e com provedores diferentes.

Nos exemplos, a instalação `a.example.com` é a instalação vigiada, e `b.example.net` vigia a primeira.

1. Na B, escolha uma organização para os jobs do watchdog. Crie uma chave de API para a A na página de chaves de API. Adicione um canal para onde os alarmes do watchdog vão, ou defina os canais padrão da organização.
2. Na A, informe a URL de ping da B com a chave no caminho. Adicione esta linha ao `engine.env` (ou ao ambiente do serviço):

   ```sh
   CRONCHK_WATCHDOG_URL=https://b.example.net/api/v1/ping/ck_<a chave do passo 1>
   ```

   Use a URL `https`: um redirecionamento a partir de `http` (status 301 ou 302) muda o `POST` para `GET`, e a API de ping responde 405.

3. Reinicie a A. O log dela mostra a linha `watchdog started` com o campo `kind` igual a `cronchk`.
4. Depois de um ou dois minutos, o painel da organização na B mostra o job `cronchk a.example.com` com uma execução Em execução.
5. Na página do job na B, escolha os canais do job, e defina o limite de alarmes e o alerta de recuperação.

O que a A envia a cada minuto:

1. O início de uma nova execução com a duração esperada `5m`.
2. Um sucesso da execução da rodada anterior. Um sucesso fecha a própria execução e cada execução aberta anterior do job. Como o início vem primeiro, o job sempre tem uma execução aberta com prazo: também quando uma requisição falha, ou quando a A para entre duas requisições.
3. O início da nova execução de novo. Ele não muda nada, e a resposta dele informa o estado da execução. Quando a B não conhece a execução da rodada anterior (alguém excluiu o job, ou a B restaurou o banco de dados), o sucesso cria uma nova execução, posterior a todas as outras, e fecha também a nova execução. Então a A inicia outra execução.

A A espera um segundo entre duas requisições. Quando a B recusa o início porque o job tem o máximo de execuções abertas que a B permite (`max_open_runs_per_job`), a A envia primeiro o sucesso, depois o início de novo.

Quando a A para, ou o checker dela para, a última execução passa do prazo cerca de 5 minutos depois do último ping. No próximo ciclo, o checker da B marca a execução como Atrasada e envia o alarme de atraso. O alarme se repete a cada 5 minutos, até o limite de alarmes do job (3 por padrão). Quando a A volta, o próximo sucesso fecha a execução atrasada, e a B envia um alerta de Recuperado (quando o alerta de recuperação do job está ligado, o padrão). Um reinício da A que leva menos de cerca de 2 minutos não envia alarme.

Notas:

- O nome do job é `cronchk` e o host da `public_url` da A (com a porta e o caminho, quando eles estão na URL). Assim uma instalação pode vigiar muitas instalações, cada uma com o próprio job. Duas instalações com a mesma `public_url` (como duas instalações de teste em `http://localhost:8080`) dividem um job, e os pings de uma escondem o alarme da outra: dê a cada uma a chave de uma organização diferente na B.
- Depois de um reinício, a A não conhece a última execução dela. A primeira rodada envia só um início, e a segunda rodada fecha as execuções de antes do reinício.
- O job vigia a instalação, e não uma instância: as instâncias da A dividem o job, e ele fica atrasado só quando todas param. Para ver uma instância que para enquanto as outras funcionam, vigie cada instância (veja a próxima seção).
- Para parar os alarmes durante um trabalho planejado na A, pause o job na B. Retome o job depois do trabalho.
- A A envia 3 pings por minuto para cada instância (às vezes 4), com um segundo entre eles. A chave e a organização dela na B precisam permitir 1 ping por segundo (`rate_limit_per_second`, 20 por padrão). Use uma organização para os jobs do watchdog, e não uma organização cujos jobs usam todo o limite de taxa dela.

## Vigiar com um serviço de heartbeat

Qualquer serviço que recebe um `GET` a cada minuto e envia um alarme quando os pings param pode vigiar a instalação, por exemplo:

- [Healthchecks.io](https://healthchecks.io), hospedado ou auto-hospedado;
- [Uptime Kuma](https://github.com/louislam/uptime-kuma), com um monitor "Push";
- Better Stack, Cronitor ou Dead Man's Snitch (monitores de heartbeat).

1. No serviço, crie uma verificação de heartbeat com período de 1 minuto e tolerância de 3 a 5 minutos.
2. Coloque a URL de ping da verificação em `CRONCHK_WATCHDOG_URL` (ou em `watchdog_url`), e reinicie o engine. O log mostra a linha `watchdog started` com o campo `kind` igual a `heartbeat`.
3. Configure as notificações do serviço.

O engine segue até 5 redirecionamentos. Um status 2xx é um sucesso. Qualquer outro status é uma rodada com falha.

## Testar o watchdog

Faça este teste depois da configuração, e depois de cada mudança do watchdog:

1. Pare o engine por 7 minutos: `docker compose stop engine`, ou `sudo systemctl stop cronchk`.
2. O destino envia um alarme: a B envia um alarme de atraso para o job `cronchk a.example.com`, ou o serviço de heartbeat envia o alarme dele.
3. Inicie o engine de novo. A B envia um alerta de Recuperado, ou o serviço de heartbeat mostra a verificação como ativa.

## O que o watchdog não vê

O watchdog mostra que o engine roda e que o checker completa os ciclos. Ele não mostra estes problemas:

| Problema | O que vigiar |
| --- | --- |
| Os jobs não alcançam a instalação: DNS, TLS ou o proxy reverso falha. Os jobs então não enviam inícios, e nenhuma execução fica atrasada. | Uma verificação de disponibilidade de fora em `https://cronchk.example.com/readyz`, com qualquer monitor de disponibilidade. |
| Um provedor não envia: os alertas são gravados, mas não chegam. | O status do provedor na página de configurações; as linhas WARN da verificação de provedor; `cronchk_provider_status` e `cronchk_delivery_attempts_total{outcome="failed"}`. |
| Um alarme não tem destinatário: um job sem canal, em uma organização sem canal padrão. | `cronchk_alerts_written_total{routed="false"}`. |
| O dispatcher fica para trás. | `cronchk_dispatcher_lag_seconds` e `cronchk_deliveries_oldest_pending_age_seconds`. |
| O checker completa os ciclos, mas fica para trás. | `cronchk_checker_lag_seconds`. |
| Uma instância de várias para, ou o checker dela trava, enquanto as outras instâncias funcionam. | `up` e `cronchk_checker_last_cycle_age_seconds` de cada instância, ou `/readyz` de cada instância. |

[Metrics](https://github.com/bbcoimbra/cronchk-oss#metrics), no README (em inglês), tem cada métrica, e `cronchk status` mostra os mesmos valores a partir do banco de dados quando você não tem Prometheus. Com o Prometheus, estas regras completam o watchdog:

| Alerta | Expressão | Por |
| --- | --- | --- |
| Watchdog falhando | `increase(cronchk_watchdog_turns_total{result=~"failed\|skipped"}[10m]) >= 3` | 0m |
| Checker parado | `cronchk_checker_last_cycle_age_seconds > 30` | 1m |
| Checker atrasado | `max(cronchk_checker_lag_seconds) > 60` | 2m |
| Dispatcher atrasado | `max(cronchk_dispatcher_lag_seconds) > 120` | 5m |
| Verificação de provedor falhou | `max by (provider) (cronchk_provider_status{status="failed"}) == 1` | 10m |
| Entregas falharam | `sum by (provider) (increase(cronchk_delivery_attempts_total{outcome="failed"}[30m])) > 0` | 0m |
| Alarmes sem destinatário | `sum(increase(cronchk_alerts_written_total{routed="false", kind=~"late\|failed"}[1h])) > 0` | 0m |

No código Markdown desta tabela, uma barra invertida escapa cada `|` de uma expressão regular: não escreva a barra invertida em um arquivo de regras. Envie esses alertas pelo Alertmanager, nunca pelo próprio cronchk.
