+++
title = "Exemplos"
description = "Monitore uma crontab, um CronJob do Kubernetes e um workflow agendado do GitHub Actions."
weight = 6
+++

Cada exemplo coloca o [`cronchk.sh`](@/docs/cronchk-sh.pt-BR.md) na frente do comando. O script precisa da URL do servidor e de uma chave de API: do `cronchk.sh init` (um arquivo), ou das variáveis de ambiente `CRONCHK_URL` e `CRONCHK_KEY`. Sem nenhum dos dois, o script escreve um aviso e executa o comando sem pings.

Escolha uma duração esperada mais longa que uma execução normal, mas mais curta que o tempo depois do qual você quer saber. Adicione um tempo de `--grace` para jobs cuja duração muda muito.

## crontab

Execute o `cronchk.sh init` uma vez como o usuário da crontab: o script então lê o `~/.config/cronchk/config` desse usuário (ou o `/etc/cronchk.conf` para o root). O cron inicia os comandos com um `PATH` curto, então defina-o na crontab, ou escreva o caminho completo `/usr/local/bin/cronchk.sh`.

```
PATH=/usr/local/bin:/usr/bin:/bin

# Toda noite às 03:00. Uma execução normal leva 10 minutos.
0 3 * * *    cronchk.sh --job nightly-backup --expect 15m -- /opt/backup.sh

# A cada 15 minutos, com 2 minutos de tempo extra e uma tag.
*/15 * * * * cronchk.sh --job queue-drain --expect 5m --grace 2m --tag queues -- /opt/drain.sh

# Um comando de shell com pipe: passe-o para o sh -c.
0 * * * *    cronchk.sh --job hourly-report --expect 10m -- sh -c '/opt/report.sh | gzip > /var/tmp/report.gz'
```

O cron envia a saída de um comando por e-mail quando o `MAILTO` está definido. O `cronchk.sh` não muda a saída, então isso funciona como antes. Um ping de falha também leva os últimos 1.000 caracteres da saída.

## CronJob do Kubernetes

Adicione o `cronchk.sh` à imagem do job. A imagem precisa do bash e do curl:

```dockerfile
RUN curl -fsSL https://cronchk.com/cronchk.sh -o /usr/local/bin/cronchk.sh \
 && chmod 755 /usr/local/bin/cronchk.sh
```

Guarde a chave em um secret:

```sh
kubectl create secret generic cronchk --from-literal=api-key=ck_…
```

Depois execute o comando pelo `cronchk.sh`:

```yaml
apiVersion: batch/v1
kind: CronJob
metadata:
  name: nightly-backup
spec:
  schedule: "0 3 * * *"
  concurrencyPolicy: Forbid
  jobTemplate:
    spec:
      backoffLimit: 0
      template:
        spec:
          restartPolicy: Never
          containers:
            - name: backup
              image: registry.example.com/backup:1.4
              command: ["cronchk.sh", "--job", "nightly-backup", "--expect", "15m", "--", "/opt/backup.sh"]
              env:
                - name: CRONCHK_URL
                  value: https://cronchk.example.com
                - name: CRONCHK_KEY
                  valueFrom:
                    secretKeyRef:
                      name: cronchk
                      key: api-key
```

- O ping de início leva o nome do pod como host.
- Aqui o `cronchk.sh` é o PID 1. Com o bash 4.3 ou mais novo, ele repassa ao comando um SIGTERM do Kubernetes, e depois envia um ping de falha com o código de saída 143.
- Quando o pod não consegue iniciar (por exemplo, a imagem não pode ser baixada), nenhum ping de início chega, então o cronchk não vê o problema. Vigie os Jobs com falha também com as ferramentas do cluster.

## GitHub Actions

Um workflow agendado baixa o `cronchk.sh`, ou usa uma cópia no repositório, e executa o passo por ele. Guarde a URL em uma variável e a chave em um secret do repositório:

```yaml
name: nightly-export
on:
  schedule:
    - cron: "0 3 * * *"
  workflow_dispatch:

jobs:
  export:
    runs-on: ubuntu-latest
    timeout-minutes: 60
    steps:
      - uses: actions/checkout@v4
      - name: Get cronchk.sh
        run: |
          curl -fsSL https://cronchk.com/cronchk.sh -o "$RUNNER_TEMP/cronchk.sh"
          chmod 755 "$RUNNER_TEMP/cronchk.sh"
      - name: Export
        env:
          CRONCHK_URL: {% raw %}${{ vars.CRONCHK_URL }}{% endraw %}
          CRONCHK_KEY: {% raw %}${{ secrets.CRONCHK_KEY }}{% endraw %}
        run: '"$RUNNER_TEMP/cronchk.sh" --job nightly-export --expect 20m -- ./scripts/export.sh'
```

- O GitHub pode iniciar um workflow agendado com atraso quando está ocupado. O prazo conta a partir do ping de início, então um início com atraso não é uma execução atrasada.
- O runner precisa alcançar a instalação. Para uma instalação em uma rede privada, use um runner auto-hospedado nessa rede.
- Uma cópia do `cronchk.sh` no repositório não depende do cronchk.com a cada execução. Atualize a cópia quando sair uma nova versão.
