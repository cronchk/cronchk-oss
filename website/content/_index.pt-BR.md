+++
title = "cronchk: saiba quando um job agendado atrasou"
description = "O cronchk é um monitor de heartbeat de código aberto e auto-hospedado para jobs agendados. Cada execução informa ao cronchk quanto tempo pode levar, e o cronchk envia um alarme quando a execução não informa sucesso a tempo."

[extra]
hero_title = "Saiba quando um job agendado atrasou."
hero_text = "O cronchk é um monitor de heartbeat de código aberto e auto-hospedado para jobs do cron, CronJobs do Kubernetes e agendamentos de CI. Cada execução informa ao cronchk quanto tempo pode levar. Quando a execução não informa sucesso a tempo, o cronchk envia um alarme, e repete o alarme até o limite de alarmes do job."
hero_install = "Instalar o cronchk"
hero_docs = "Ler a documentação"
hero_code = '''# Uma vez em cada máquina que executa jobs
curl -fsSL https://cronchk.com/cronchk.sh -o /usr/local/bin/cronchk.sh
chmod +x /usr/local/bin/cronchk.sh
cronchk.sh init

# Na crontab
PATH=/usr/local/bin:/usr/bin:/bin
0 3 * * * cronchk.sh --job nightly-backup --expect 15m -- /opt/backup.sh'''

how_title = "Como funciona"
dash_title = "Todos os jobs em uma página"
dash_text = "O painel de cada organização mostra primeiro os jobs com problema, com as execuções abertas, os prazos e as execuções recentes. Ele se atualiza sozinho."
features_title = "O que o cronchk faz"
providers_title = "Os seus provedores"
providers_text = "Cada instalação usa as próprias contas de provedores. Use dois provedores, para que os alertas cheguem mesmo quando um provedor parar."
providers_more = "Configurar os provedores"
examples_title = "cronchk.sh"
examples_text = "Coloque o `cronchk.sh` na frente do comando. O comando roda como antes: a mesma saída e o mesmo código de saída."
examples_more = "Ler a referência do cronchk.sh"
install_title = "Instalação"
install_text = "O Docker Compose inicia o engine e o Postgres em um servidor. Depois coloque um proxy reverso com TLS na frente do engine."
install_code = '''git clone https://github.com/bbcoimbra/cronchk-oss.git cronchk && cd cronchk
git clone https://github.com/bbcoimbra/cronchk-providers-oss.git providers
printf 'POSTGRES_PASSWORD=%s\nCRONCHK_PUBLIC_URL=https://cronchk.example.com\nCRONCHK_CONFIG_FILE=./cronchk.toml\n' \
  "$(openssl rand -hex 32)" > .env
cp cronchk.toml.example cronchk.toml && chmod 644 cronchk.toml
docker compose up --detach --build --wait
docker compose exec engine /cronchk create-user --email ana@example.com --name "Ana" --organization "Acme" --language pt-BR'''
install_more = "Ler o guia de instalação"
faq_title = "Perguntas"

dash_counts = [
  { status = "running", count = 3 },
  { status = "ok", count = 41 },
  { status = "late", count = 1 },
  { status = "failed", count = 1 },
  { status = "paused", count = 2 },
]

[[extra.how]]
title = "Envolva o job"
text = "O `cronchk.sh` executa o seu comando. Antes do comando, ele envia um início com a duração esperada. Depois do comando, ele envia um sucesso, ou uma falha com o código de saída e o fim da saída."

[[extra.how]]
title = "O cronchk vigia o prazo"
text = "O engine mantém cada execução aberta até o sucesso dela. As execuções de um job podem se sobrepor: cada execução tem o próprio prazo."

[[extra.how]]
title = "Você recebe o alarme"
text = "Quando um prazo passa, ou uma execução falha, o cronchk envia um alerta pelo Telegram ou por e-mail. Um alarme de atraso se repete a cada duração esperada, até o limite de alarmes do job, enquanto a execução não termina. Um alerta de recuperação avisa que o job está bem de novo."

[[extra.dash_rows]]
job = "invoice-export"
status = "late"
last_start = "há 52 min"
open = "atrasado há 7 min"
duration = "41 min"
recent = ["ok", "ok", "ok", "ok", "late"]

[[extra.dash_rows]]
job = "crm-sync"
status = "failed"
last_start = "há 8 min"
open = "–"
duration = "2 min"
recent = ["ok", "ok", "failed", "ok", "failed"]

[[extra.dash_rows]]
job = "nightly-backup"
status = "running"
last_start = "há 12 min"
open = "prazo em 3 min"
duration = "14 min"
recent = ["ok", "ok", "ok", "ok", "ok"]

[[extra.dash_rows]]
job = "search-reindex"
status = "running"
last_start = "há 3 min"
open = "prazo em 27 min"
duration = "29 min"
recent = ["ok", "ok", "late", "ok", "ok"]

[[extra.dash_rows]]
job = "cert-renew"
status = "ok"
last_start = "há 6 h"
open = "–"
duration = "18 s"
recent = ["ok", "ok", "ok", "ok", "ok"]

[[extra.dash_rows]]
job = "weekly-report"
status = "paused"
last_start = "há 3 dias"
open = "–"
duration = "4 min"
recent = ["ok", "ok", "ok", "ok", "ok"]

[[extra.features]]
title = "Um prazo para cada execução"
text = "Cada início informa a própria duração esperada, então um job pode levar 5 minutos na segunda-feira e 2 horas no fim do mês. Você não configura nada para cada job: o primeiro ping cria o job."

[[extra.features]]
title = "Execuções que se sobrepõem"
text = "Duas execuções de um job podem ficar abertas ao mesmo tempo. O cronchk acompanha cada execução pelo `run_id` dela."

[[extra.features]]
title = "Alarmes que se repetem"
text = "Um alarme de atraso se repete a cada duração esperada, até o limite de alarmes do job. Um alerta de falha chega na hora, com o código de saída e o fim da saída."

[[extra.features]]
title = "Um wrapper de uma linha"
text = "O `cronchk.sh` é um arquivo bash. Ele precisa só do bash 3.2 ou mais novo e do curl. Ele nunca muda a saída nem o código de saída do seu comando."

[[extra.features]]
title = "Auto-hospedado"
text = "Um binário estático ou um contêiner, e o Postgres. Os dados dos seus jobs e as suas contas de provedores ficam na sua rede."

[[extra.features]]
title = "Equipes"
text = "Organizações com papéis, convites e chaves de API; canais para cada job e canais padrão; um registro de alertas com o resultado de cada entrega."

[[extra.features]]
title = "Observabilidade"
text = "Endpoints de saúde, métricas do Prometheus, `cronchk status`, e um watchdog que envia um alarme quando a própria instalação para."

[[extra.features]]
title = "Limites para cada organização"
text = "Limites de taxa, e limites de jobs, execuções abertas, canais e entregas por dia, para que uma organização não esgote a instalação."

[[extra.features]]
title = "Português e inglês"
text = "O webapp, os alertas e o `cronchk.sh` falam português do Brasil e inglês."

[[extra.providers]]
name = "Telegram"
text = "Um bot envia para grupos, canais e pessoas."

[[extra.providers]]
name = "E-mail"
text = "Mensagens de texto pelo seu servidor SMTP."

[[extra.examples]]
title = "Uma linha da crontab"
code = '''PATH=/usr/local/bin:/usr/bin:/bin
0 3 * * * cronchk.sh --job nightly-backup --expect 15m -- /opt/backup.sh'''

[[extra.examples]]
title = "Tempo extra, tags e metadados"
code = "cronchk.sh --job db-dump --expect 30m --grace 10m --tag db --tag prod --meta size=large -- /opt/db-dump.sh"

[[extra.examples]]
title = "Um comando de shell"
code = "cronchk.sh --job cleanup --expect 5m -- sh -c 'find /tmp/exports -mtime +7 -delete'"

[[extra.faq]]
q = "Qual é a diferença entre o cronchk e um monitor de disponibilidade?"
a = "Um monitor de disponibilidade verifica que um serviço responde. O cronchk verifica que um job agendado rodou e terminou a tempo. O job envia os pings, então o cronchk não precisa de acesso às suas máquinas."

[[extra.faq]]
q = "O cronchk vê um job que nunca começa?"
a = "Não. O cronchk envia um alarme para uma execução que começou e não terminou a tempo, e para uma execução que falhou. Um job que nunca começa não envia ping. Verificações de inícios perdidos estão no plano de uma versão futura."

[[extra.faq]]
q = "Um problema de rede ou uma queda do cronchk pode quebrar os meus jobs?"
a = "Não. O `cronchk.sh` tenta cada ping até 4 vezes em no máximo 30 segundos, e depois escreve um aviso no stderr. O comando sempre roda, e o código de saída dele não muda."

[[extra.faq]]
q = "Quem pode ver os meus dados?"
a = "Só você. Cada instalação guarda os dados no próprio Postgres; o cronchk.com não tem cópia. O log do engine nunca contém um segredo, um destinatário ou o conteúdo de um ping."

[[extra.faq]]
q = "Uma instalação pode atender muitas equipes?"
a = "Sim. Uma instalação tem organizações, cada uma com os próprios membros, chaves de API, canais e limites. Antes de abrir o cadastro para todos, leia a nota sobre o cadastro aberto no [guia de instalação](@/docs/install.pt-BR.md#cadastro-aberto)."

[[extra.faq]]
q = "Como sei que o próprio cronchk funciona?"
a = "Configure um [watchdog](@/docs/watchdog.pt-BR.md): a cada minuto, o engine envia um ping para outra instalação do cronchk ou para um serviço de heartbeat, e esse serviço envia um alarme quando os pings param."

[[extra.faq]]
q = "Quanto custa?"
a = "O cronchk é software livre sob a licença MIT. Você paga só pelo seu servidor e pelos seus provedores, como um serviço de SMTP."
+++
