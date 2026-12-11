# Alert text (en-US). The engine joins the lines of a message with line
# breaks, and leaves out a line when its value is not known.
# Variables are plain text: the providers escape them when necessary.

## Late

alert-late-title = Late: { $job }
alert-late-body = Run { $run_id } did not report a success in { $expected }.
alert-late-body-no-duration = Run { $run_id } did not report a success before its deadline.
alert-alarm-count = Alarm { $alarm_number } of { $alarm_limit }.

## Failed

alert-failed-title = Failed: { $job }
alert-failed-body = Run { $run_id } reported a failure.
alert-exit-code = Exit code: { $exit_code }
alert-message = Message: { $message }

## Recovered

alert-recovered-title = Recovered: { $job }
alert-recovered-body = Run { $run_id } reported a success. { $resolved_runs ->
    [one] { $resolved_runs } open incident is closed.
   *[other] { $resolved_runs } open incidents are closed.
}
alert-recovered-body-short = Run { $run_id } reported a success. The incident is closed.

## Test

alert-test-title = Test message from cronchk
alert-test-body = This test message comes from the organization { $organization }. The channel works.

## Lines that more than one alert uses

alert-started = Started: { $started_at }
alert-host = Host: { $host }
alert-unknown-job = (unknown job)
alert-unknown-run = (unknown run)
alert-unknown-organization = (unknown organization)

## Durations

duration-days = { $count ->
    [one] { $count } day
   *[other] { $count } days
}
duration-hours = { $count ->
    [one] { $count } hour
   *[other] { $count } hours
}
duration-minutes = { $count ->
    [one] { $count } minute
   *[other] { $count } minutes
}
duration-seconds = { $count ->
    [one] { $count } second
   *[other] { $count } seconds
}

## Receiver confirmation (open sign-up). An email has the link after the text.

confirm-email-title = Confirm the alerts of { $organization }
confirm-email-body = The organization { $organization } on cronchk wants to send its alerts to this email address. To accept, open the link below and confirm. If you do not want these alerts, ignore this message: no alert comes to this address. The link stops working in { $days } days.
confirm-whatsapp-title = cronchk code: { $code }
confirm-whatsapp-body = The organization { $organization } wants to send its cronchk alerts to this phone number. To accept, give the code { $code } to an admin of the organization. If you do not want these alerts, ignore this message. The code stops working in { $days } days.
