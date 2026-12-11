# Alert text (pt-BR). The engine joins the lines of a message with line
# breaks, and leaves out a line when its value is not known.
# Variables are plain text: the providers escape them when necessary.
# Portuguese puts 0 in the plural category "one", so the durations have an
# exact [0] variant.

## Late

alert-late-title = Atrasado: { $job }
alert-late-body = A execução { $run_id } não informou sucesso em { $expected }.
alert-late-body-no-duration = A execução { $run_id } não informou sucesso antes do prazo.
alert-alarm-count = Alarme { $alarm_number } de { $alarm_limit }.

## Failed

alert-failed-title = Falhou: { $job }
alert-failed-body = A execução { $run_id } informou uma falha.
alert-exit-code = Código de saída: { $exit_code }
alert-message = Mensagem: { $message }

## Recovered

alert-recovered-title = Recuperado: { $job }
alert-recovered-body = A execução { $run_id } informou sucesso. { $resolved_runs ->
    [one] { $resolved_runs } incidente aberto foi fechado.
   *[other] { $resolved_runs } incidentes abertos foram fechados.
}
alert-recovered-body-short = A execução { $run_id } informou sucesso. O incidente foi fechado.

## Test

alert-test-title = Mensagem de teste do cronchk
alert-test-body = Esta mensagem de teste vem da organização { $organization }. O canal funciona.

## Lines that more than one alert uses

alert-started = Início: { $started_at }
alert-host = Host: { $host }
alert-unknown-job = (job desconhecido)
alert-unknown-run = (execução desconhecida)
alert-unknown-organization = (organização desconhecida)

## Durations

duration-days = { $count ->
    [0] 0 dias
    [one] { $count } dia
   *[other] { $count } dias
}
duration-hours = { $count ->
    [0] 0 horas
    [one] { $count } hora
   *[other] { $count } horas
}
duration-minutes = { $count ->
    [0] 0 minutos
    [one] { $count } minuto
   *[other] { $count } minutos
}
duration-seconds = { $count ->
    [0] 0 segundos
    [one] { $count } segundo
   *[other] { $count } segundos
}

## Confirmação do destinatário (cadastro aberto). O e-mail traz o link depois do texto.

confirm-email-title = Confirme os alertas de { $organization }
confirm-email-body = A organização { $organization } no cronchk quer enviar os alertas dela para este endereço de e-mail. Para aceitar, abra o link abaixo e confirme. Se você não quer esses alertas, ignore esta mensagem: nenhum alerta chegará a este endereço. O link deixa de funcionar em { $days } dias.
confirm-whatsapp-title = Código do cronchk: { $code }
confirm-whatsapp-body = A organização { $organization } quer enviar os alertas do cronchk dela para este número de telefone. Para aceitar, passe o código { $code } para um administrador da organização. Se você não quer esses alertas, ignore esta mensagem. O código deixa de funcionar em { $days } dias.
