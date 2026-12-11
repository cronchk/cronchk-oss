# Webapp text (pt-BR).

## Layout

footer-text = cronchk, código aberto sob a licença MIT
legal-terms = Termos de uso
legal-privacy = Política de privacidade
legal-accept = Ao continuar, você aceita
legal-terms-text = os termos de uso
legal-privacy-text = a política de privacidade
legal-and = e

## Start page

home-title = Seus jobs agendados, monitorados
home-text = O cronchk avisa quando um job agendado não informa sucesso a tempo.
home-login = Entrar
home-signup = Criar conta

## Errors

error-not-found-title = Página não encontrada
error-not-found-text = A página não existe, ou você não pode abri-la.
error-internal-title = Algo deu errado
error-internal-text = O servidor não pode mostrar esta página agora. Tente de novo em instantes.
error-busy-title = O servidor está ocupado
error-busy-text = A página demorou demais. Tente de novo em instantes.
error-method-title = Esta página não aceita este pedido
error-method-text = Abra a página por um link, ou volte para a página inicial.
error-forbidden-title = Este pedido não é permitido
error-forbidden-text = O formulário veio de outro site, ou você não pode fazer isto. Abra a página de novo e tente outra vez.
error-too-many-title = Tentativas demais
error-too-many-text = Espere um minuto e tente de novo.
error-bad-request-title = O pedido não é válido
error-bad-request-text = A página recebeu dados que não consegue ler. Abra a página de novo e tente outra vez.
error-back-home = Ir para a página inicial

## Navigation

nav-login = Entrar
nav-signup = Criar conta
nav-logout = Sair

## Forms

form-name = Nome
form-email = E-mail
form-password = Senha
form-password-hint = No mínimo 10 caracteres.
form-language = Idioma
language-en-US = English
language-pt-BR = Português (Brasil)

## Sign-up

signup-title = Criar uma conta
signup-organization = Nome da organização
signup-submit = Criar a conta
signup-closed = Esta instalação aceita novos usuários somente com convite. Peça um convite a um admin da sua organização.
signup-no-user = Esta instalação ainda não tem usuários. O operador cria o primeiro usuário no servidor com o comando cronchk create-user. Depois, esse usuário pode convidar outras pessoas.
signup-have-account = Já tem uma conta? Entre.

## Log-in

login-title = Entrar
login-submit = Entrar
login-failed = O e-mail ou a senha não está correto.
login-no-account = Não tem uma conta? Crie uma.

## Start page for a user

home-hello = Olá, { $name }
home-organizations = Suas organizações
home-no-organizations = Você não está em nenhuma organização.

## Profile

profile-title = Seu perfil
profile-save = Salvar
profile-saved = O perfil foi salvo.
profile-password-title = Trocar a senha
profile-current-password = Senha atual
profile-new-password = Nova senha
profile-password-save = Trocar a senha
profile-password-saved = A senha foi trocada. Suas outras sessões foram encerradas.
profile-password-wrong = A senha atual não está correta.

## Form errors

error-input-name = Escreva um nome de 1 a 80 caracteres.
error-input-email = Escreva um e-mail válido.
error-input-password = A senha deve ter 10 caracteres ou mais.
error-input-language = Selecione um idioma da lista.
error-input-organization = Escreva um nome de organização de 1 a 80 caracteres.
error-email-taken = Já existe uma conta com este e-mail. Entre.

## Organizations

home-new-organization = Criar uma organização
org-all = Todas as suas organizações
org-your-role = Seu papel: { $role }
org-new-title = Criar uma organização
org-alert-language = Idioma dos alertas
org-alert-language-hint = Os alertas desta organização usam este idioma.
org-new-submit = Criar a organização
org-too-many = Você já é proprietário do número máximo de organizações ({ $limit }).
role-owner = Proprietário
role-admin = Admin
role-member = Membro

## Members

members-title = Membros
members-role = Papel
members-joined = Desde
members-change-role = Alterar
members-remove = Remover
members-remove-confirm = Remover este membro da organização?
members-leave = Sair
members-leave-confirm = Sair desta organização?
members-last-owner = A organização precisa manter um proprietário. Torne outro membro proprietário antes.
members-too-many-owned = Esta pessoa já é proprietária do número máximo de organizações.
members-not-member = Esta pessoa não é membro.
members-bad-role = Selecione um papel da lista.
members-already-member = Esta pessoa já é membro.
members-too-many-invitations = A organização tem o número máximo de convites pendentes (100).
members-invite-title = Convidar uma pessoa
members-invite-hint = O link vale por 7 dias. Envie-o você mesmo para a pessoa.
members-invite = Criar um convite
members-invited = O convite está pronto. Copie o link agora: ele não aparece de novo.
members-invitation-link = O link do convite:
members-pending = Convites pendentes
members-expires = Válido até
members-revoke = Revogar

## Invitation page

invite-title = Convite
invite-text = Você tem um convite para entrar em { $organization }.
invite-role = Papel: { $role }
invite-join = Entrar na organização
invite-other-email = Este convite é para { $email }. Saia e entre com esse e-mail.
invite-log-in = Entre como { $email } para aceitar o convite.
invite-already-member = Você já é membro desta organização. Peça a um admin para alterar o seu papel.
invite-email-taken = Agora existe uma conta com este e-mail. Entre para aceitar o convite.
invite-sign-up = Criar a conta e entrar

## API keys

keys-title = Chaves de API
keys-created = A chave está pronta. Copie-a agora: ela não aparece de novo.
keys-ping-url = Os jobs enviam os pings para esta URL:
keys-env-hint = Informe estes dois valores ao cronchk.sh init, ou defina-os no ambiente do job:
keys-none = A organização não tem chaves de API.
keys-key = Chave
keys-created-at = Criada
keys-last-used = Último uso
keys-never = Nunca
keys-revoked-at = Revogada { $time }
keys-revoke = Revogar
keys-revoke-confirm = Revogar esta chave? Os jobs que a usam não poderão enviar pings.
keys-new-title = Criar uma chave
keys-name-hint = Um nome para a chave, como o servidor que a usa.
keys-create = Criar a chave
keys-bad-name = Escreva um nome de chave de 1 a 60 caracteres.
keys-too-many = A organização tem o número máximo de chaves ativas (100). Revogue uma chave antes.

## Job status

job-status-running = Em execução
job-status-ok = OK
job-status-late = Atrasado
job-status-failed = Falhou
job-status-paused = Pausado
job-status-new = Novo
job-status-removed = Removido

## Dashboard

dashboard-total = { $count ->
    [0] { $count } jobs
    [one] { $count } job
   *[other] { $count } jobs
}
dashboard-refresh-hint = { $seconds ->
    [one] O painel é atualizado a cada segundo.
   *[other] O painel é atualizado a cada { $seconds } segundos.
}
dashboard-empty = Nenhum job ainda. Um job aparece quando chega o primeiro ping.
dashboard-empty-keys = Crie uma chave de API para enviar pings.
dashboard-ping-url = Os jobs enviam os pings para esta URL:
dashboard-hidden = A tabela mostra os primeiros { $shown } jobs de { $total }.
dashboard-col-job = Job
dashboard-col-status = Status
dashboard-col-last-start = Último início
dashboard-col-deadline = Execuções abertas
dashboard-col-duration = Última duração
dashboard-col-recent = Execuções recentes
dashboard-ago = há { $time }
dashboard-start-title = Início: { $time } UTC
dashboard-due-in = prazo em { $time }
dashboard-late-by = atrasado há { $time }
dashboard-deadline-title = Prazo: { $time } UTC
dashboard-more-open = { $count ->
    [one] mais { $count } execução aberta
   *[other] mais { $count } execuções abertas
}
dashboard-recent-label = { $count ->
    [one] A última execução
   *[other] As últimas { $count } execuções, da mais antiga à mais recente
}
dashboard-stale = Estes dados não estão atualizados: a última atualização falhou. Recarregue a página.

## Job page

job-expected = Duração esperada
job-alarm-limit = Limite de alarmes
job-alarm-limit-hint = O máximo de alarmes de atraso para uma execução, contando o primeiro.
job-recovery-notice = Alerta de recuperação
job-recovery-notice-hint = Enviar um alerta quando o incidente de uma execução atrasada ou com falha for encerrado.
job-yes = ligado
job-no = desligado
job-pause = Pausar
job-resume = Retomar
job-delete = Excluir o job
job-delete-confirm = Excluir este job e suas execuções? O registro de alertas permanece. Um novo ping com este nome cria um novo job.
job-save = Salvar as configurações
job-open-runs = Execuções abertas
job-history = Histórico de execuções
job-no-runs = Este job não tem execuções.
job-col-run = Execução
job-col-started = Início
job-col-deadline = Prazo
job-col-alarms = Alarmes
job-col-duration = Duração
job-col-host = Host
job-col-exit-code = Código de saída
job-col-message = Mensagem
job-show-message = Mostrar
job-remove-run = Remover
job-remove-run-confirm = Remover esta execução aberta? Os alarmes dela param, e nenhum alerta de recuperação é enviado.
job-newest-runs = Execuções mais recentes
job-older-runs = Execuções mais antigas

## Alert log

alerts-title = Registro de alertas
alerts-size = { $count ->
    [one] O último alerta (no máximo { $limit }).
   *[other] Os últimos { $count } alertas (no máximo { $limit }).
}
alerts-empty = Nenhum alerta ainda.
alerts-col-time = Horário
alerts-col-kind = Alerta
alerts-col-deliveries = Entregas
alerts-time-title = { $time } UTC
alerts-job-deleted = excluído
alerts-no-deliveries = Nenhum canal
alerts-delivery-limited = Não enviado: a organização atingiu o limite diário de entregas
alerts-last-error = Último erro
alerts-attempts = { $count ->
    [0] { $count } tentativas
    [one] { $count } tentativa
   *[other] { $count } tentativas
}
alerts-kind-late = Atrasado, alarme { $number }
alerts-kind-failed = Falhou
alerts-kind-recovered = Recuperado
alerts-kind-test = Teste
delivery-status-pending = Pendente
delivery-status-sent = Enviado
delivery-status-failed = Falhou

## Providers

provider-telegram = Telegram
provider-slack = Slack
provider-email = E-mail
provider-whatsapp = WhatsApp
receiver-hint-telegram = um ID de chat, como -1001234567890, ou o nome de um canal público, como @ops_alerts.
receiver-hint-slack = um ID de canal, como C0123456789, ou um ID de membro, como U0123ABCD.
receiver-hint-email = um endereço de e-mail, como ops@example.com.
receiver-hint-whatsapp = um número de telefone no formato internacional, como +5511912345678.
receiver-hint-other = um destinatário no formato do provedor.

## Channels

channels-title = Canais
channels-intro = Um canal envia alertas por um provedor para uma lista de destinatários.
channels-none = A organização não tem canais. Os alertas não chegam a ninguém até você adicionar um canal.
channels-no-providers = Esta instalação não tem provedores de notificação. O operador os adiciona no cronchk.toml.
channels-second-type = Adicione um segundo tipo de canal. Se um provedor parar, os alertas ainda chegam pelo outro.
channels-provider = Provedor
channels-receivers = Destinatários
channels-receivers-hint = Escreva um destinatário por linha, de 1 a 20 destinatários. Cada provedor aceita:
channels-routing = Roteamento
channels-state-enabled = Ativo
channels-state-disabled = Desativado
channels-state-default = Padrão
channels-not-configured = Não configurado
channels-default-label = Canal padrão
channels-default-hint = Os jobs sem canais próprios enviam seus alertas para os canais padrão.
channels-enabled-label = Ativo
channels-enabled-hint = Um canal desativado não recebe alertas. Um teste ainda chega a ele.
channels-edit = Alterar
channels-delete = Excluir
channels-delete-confirm = Excluir este canal? Os jobs que o usam deixam de enviar alertas para ele.
channels-test = Enviar um teste
channels-new-title = Adicionar um canal
channels-create = Adicionar o canal
channels-edit-title = Alterar o canal
channels-save = Salvar
channels-created = O canal foi adicionado.
channels-changed = O canal foi alterado.
channels-deleted = O canal foi excluído.
channels-tested = O alerta de teste está na fila. O registro de alertas mostra o resultado para cada destinatário.
channels-test-no-provider = Esta instalação não configura o provedor deste canal. O teste não pode ser enviado.
channels-provider-missing = Esta instalação não configura o provedor { $provider }. Escolha um provedor da lista.
channels-bad-name = Escreva um nome de canal de 1 a 60 caracteres.
channels-name-taken = Já existe um canal com este nome. Escreva outro nome.
channels-too-many = { $limit ->
    [one] A organização já tem 1 canal, o limite desta instalação. Exclua um canal que você não usa.
   *[other] A organização já tem { $limit } canais, o limite desta instalação. Exclua um canal que você não usa.
}
channels-test-delivery-limit = { $limit ->
    [one] Este teste passaria do limite diário de entregas da organização: 1 entrega em 24 horas. O teste não pode ser enviado. Tente de novo mais tarde.
   *[other] Este teste passaria do limite diário de entregas da organização: { $limit } entregas em 24 horas. O teste não pode ser enviado. Tente de novo mais tarde.
}
channels-bad-provider = Escolha um provedor da lista.
channels-no-receivers = Escreva pelo menos um destinatário.
channels-too-many-receivers = Um canal pode ter no máximo { $limit } destinatários.
channels-bad-receiver = Linha { $line }: “{ $receiver }” não é um destinatário válido. Escreva { $hint }
channels-not-allowed = Não permitido
channels-test-not-allowed = Esta instalação não permite o provedor deste canal. O teste não pode ser enviado.
channels-test-no-receiver = Nenhum destinatário deste canal pode receber alertas ainda: nenhum confirmou, ou o domínio dele não é permitido. O teste não pode ser enviado.
channels-provider-not-allowed = Esta instalação não permite o provedor { $provider }. Escolha um provedor da lista.
channels-bad-domain = Linha { $line }: o domínio de “{ $receiver }” não é permitido nesta instalação. Escreva um endereço em { $domains }.
channels-confirm-hint = Destinatários de e-mail e de WhatsApp só recebem alertas depois de confirmar. Cada destinatário novo recebe uma mensagem com um link (e-mail) ou um código (WhatsApp). A pessoa dona do número passa o código para você: escreva-o ao lado do destinatário.
channels-confirmation-sent = A mensagem de confirmação foi enviada.
channels-receiver-confirmed = O destinatário foi confirmado. Ele recebe os alertas a partir de agora.
channels-confirmations-sent = { $count ->
    [one] Uma mensagem de confirmação foi para 1 destinatário. Ele recebe alertas depois de confirmar.
   *[other] Mensagens de confirmação foram para { $count } destinatários. Cada um recebe alertas depois de confirmar.
}
channels-confirmations-unsent = { $count ->
    [one] 1 destinatário não recebeu mensagem de confirmação. Envie de novo mais tarde.
   *[other] { $count } destinatários não receberam mensagem de confirmação. Envie de novo mais tarde.
}
channels-confirmation-failed = O provedor não aceitou a mensagem de confirmação. Tente de novo mais tarde.
channels-code-wrong = O código não está correto. Escreva os 6 dígitos da última mensagem.
channels-code-expired = Este código não funciona mais. Envie uma nova mensagem de confirmação.
channels-code-blocked = Este destinatário teve códigos errados demais. Tente de novo depois de 24 horas.
receiver-confirmed = Confirmado
receiver-waiting = Não confirmado: mensagem enviada em { $time }
receiver-not-sent = Não confirmado: sem mensagem
receiver-domain-not-allowed = Domínio não permitido
confirm-send = Enviar uma confirmação
confirm-code-label = Código
confirm-code-submit = Confirmar

## Settings

settings-title = Configurações
settings-save = Salvar
settings-saved = As configurações foram salvas.
settings-owner-only = Só um proprietário pode alterar estas configurações.
settings-providers-title = Provedores de notificação
settings-providers-hint = O cronchk testa as configurações de cada provedor ao iniciar. O operador encontra os detalhes no log do servidor.
settings-provider-status = Status
settings-provider-ok = Funciona
settings-provider-failed = Não funciona
settings-provider-timeout = Sem resposta a tempo
settings-provider-pending = Ainda não testado
settings-checked-at = Testado em { $time }
settings-test-title = Enviar uma mensagem de teste
settings-test-hint = A mensagem sai na hora pelo provedor. Ela não entra no registro de alertas.
settings-receiver = Destinatário
settings-test-send = Enviar o teste
settings-test-sent = O provedor aceitou a mensagem de teste.
settings-test-failed = O provedor não aceitou a mensagem de teste: { $error }
settings-test-timeout = O provedor não respondeu em { $seconds } segundos. A mensagem ainda pode chegar.
settings-test-bad-receiver = O destinatário não é válido. Escreva { $hint }
settings-test-bad-domain = O domínio deste endereço de e-mail não é permitido nesta instalação. Escreva um endereço em { $domains }.
settings-test-not-confirmed = Este destinatário não confirmou os alertas desta organização. Adicione-o a um canal e confirme-o, depois envie o teste.

## Job routing

job-channels = Canais
job-channels-none = Esta organização ainda não tem canais.
job-channels-create = Criar um canal
job-channels-hint = Sem canal selecionado, os alertas deste job vão para os canais padrão: { $channels }.
job-channels-hint-no-default = Sem canal selecionado, os alertas deste job vão para os canais padrão. Esta organização não tem canal padrão ativo.
job-channel-default = padrão
job-channel-off = desligado
job-channels-save = Salvar os canais
job-channels-invalid = Os canais não mudaram: um canal selecionado não existe mais, ou a seleção tem mais de 50 canais.
job-channels-all-off = Todos os canais deste job estão desligados: os alertas dele não vão para lugar nenhum. Ligue um canal ou selecione outro canal.

## Página de confirmação do destinatário (o link do e-mail de confirmação)

confirm-title = Confirmar os alertas
confirm-text = A organização { $organization } quer enviar os alertas do cronchk dela para { $receiver }.
confirm-hint = Confirme só se você quer esses alertas. Se não quer, feche esta página: nenhum alerta vai para este endereço.
confirm-button = Confirmar
confirm-done = { $receiver } foi confirmado. Ele recebe os alertas de { $organization } a partir de agora.
confirm-invalid = Este link não funciona. Ele expirou ou uma mensagem mais nova o substituiu: use o link da mensagem mais recente ou peça à organização que envie uma nova.
