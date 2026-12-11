+++
title = "cronchk.sh"
description = "O wrapper de jobs: instale, execute o init, e coloque-o na frente de cada comando."
weight = 4
+++

O `cronchk.sh` executa um comando e envia os pings dele: um início antes do comando, depois um sucesso, ou uma falha com o código de saída e os últimos 1.000 caracteres da saída. Ele precisa do bash 3.2 ou mais novo e do curl.

## Instalar

Instale-o em cada máquina que executa jobs, depois execute o `init`:

```sh
curl -fsSL https://cronchk.com/cronchk.sh -o /usr/local/bin/cronchk.sh
chmod 755 /usr/local/bin/cronchk.sh
cronchk.sh init
```

O script também está no repositório do engine, em `scripts/cronchk.sh`. [Baixar o cronchk.sh](/cronchk.sh).

O `cronchk.sh init` pede a URL do servidor e uma chave de API. Ele as guarda com o modo 600 em `~/.config/cronchk/config`, ou em `/etc/cronchk.conf` quando o root o executa. Depois ele envia um ping de teste (um início e um sucesso) para o job `cronchk-sh-test`. Pressione Enter para manter o valor que uma pergunta mostra. Sem entrada (por exemplo em um script de provisionamento), o `init` usa `CRONCHK_URL` e `CRONCHK_KEY` do ambiente.

`CRONCHK_URL` e `CRONCHK_KEY` no ambiente substituem os valores do arquivo. O script lê o arquivo como dados: ele não o executa.

## Usar

Coloque o comando depois de `--`:

```
0 3 * * * cronchk.sh --job nightly-backup --expect 15m -- /opt/backup.sh
```

| Opção | Significado |
| --- | --- |
| `--job NOME` | O nome do job (obrigatório). De 1 a 100 caracteres. |
| `--expect DURAÇÃO` | A duração esperada (obrigatória), como `90s`, `15m`, `1h30m` ou `2d`. De 5 segundos a 35 dias. |
| `--grace DURAÇÃO` | Tempo extra antes de a execução ficar atrasada. 35 dias ou menos. |
| `--tag TAG` | Uma tag, de 1 a 50 caracteres. Repita a opção para mais tags (10 ou menos). |
| `--meta CHAVE=VALOR` | Um valor de metadados, como texto. Repita a opção para mais valores (4 KB ou menos em JSON). |

O comando roda como um programa, e não como um builtin do shell. Para um comando de shell, use `-- sh -c '...'`. A página de [exemplos](@/docs/examples.pt-BR.md) tem mais usos.

## O que o script faz

- Os bytes do stdout e do stderr não mudam, e o stdin vai para o comando. Quando o stdout e o stderr vão para o mesmo arquivo (como no cron), eles continuam um só fluxo, na mesma ordem. Quando o stdout ou o stderr é um terminal, o script não copia a saída: o comando fica com o terminal, e o ping de falha não tem saída.
- Cada ping faz no máximo 4 tentativas em no máximo 30 segundos. Ele tenta de novo depois de um erro de rede, 408, 429 e 5xx. Ele não tenta de novo depois de 400, 401 ou 413. Quando um ping falha, o script escreve um aviso no stderr, e o comando roda. Depois de um 401 no início, o script não envia o ping do fim.
- Um sinal para o grupo de processos (por exemplo Ctrl-C, `timeout` ou uma parada do systemd) para o comando. Então o script envia o ping de falha com o código de saída (130 para SIGINT, 143 para SIGTERM). Com o bash 4.3 ou mais novo, o script também repassa ao comando um SIGTERM que recebe (por exemplo como PID 1 em um contêiner). Um bash mais antigo (como o `/bin/bash` do macOS) não consegue fazer isso. Se um sinal chega antes de o comando começar, o comando não roda, e o script envia um ping de falha.
- As mensagens ficam em pt-BR quando `LC_ALL`, `LC_MESSAGES` ou `LANG` (o primeiro que está definido) começa com `pt`. Senão, elas ficam em en-US.

## Códigos de saída

| Código de saída | Significado |
| --- | --- |
| O código de saída do comando | Uma falha de ping nunca o muda. |
| 2 | Um argumento não é válido. O comando não roda. O comando também pode sair com 2: procure `cronchk.sh: error:` (ou `cronchk.sh: erro:`) no stderr. |
| 127 | O comando não foi encontrado. |
| 128 + o número do sinal | Um sinal de parada chegou antes de o comando começar. |

O `cronchk.sh init` sai com 0 quando o ping de teste está correto, com 1 quando o ping de teste falha ou o arquivo não pode ser gravado (o arquivo fica), e com 2 quando uma resposta não é válida ou a entrada termina.
