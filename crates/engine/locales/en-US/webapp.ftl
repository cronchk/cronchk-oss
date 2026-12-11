# Webapp text (en-US).

## Layout

footer-text = cronchk, open source under the MIT license
legal-terms = Terms of use
legal-privacy = Privacy policy
legal-accept = When you continue, you accept
legal-terms-text = the terms of use
legal-privacy-text = the privacy policy
legal-and = and

## Start page

home-title = Your scheduled jobs, watched
home-text = cronchk tells you when a scheduled job does not report a success in time.
home-login = Log in
home-signup = Sign up

## Errors

error-not-found-title = Page not found
error-not-found-text = The page does not exist, or you cannot open it.
error-internal-title = Something went wrong
error-internal-text = The server cannot show this page now. Try again in a moment.
error-busy-title = The server is busy
error-busy-text = The page took too long. Try again in a moment.
error-method-title = This page does not take this request
error-method-text = Open the page with a link, or go back to the start page.
error-forbidden-title = This request is not allowed
error-forbidden-text = The form came from another site, or you cannot do this. Open the page again and try again.
error-too-many-title = Too many attempts
error-too-many-text = Wait one minute and try again.
error-bad-request-title = The request is not valid
error-bad-request-text = The page got data that it cannot read. Open the page again and try again.
error-back-home = Go to the start page

## Navigation

nav-login = Log in
nav-signup = Sign up
nav-logout = Log out

## Forms

form-name = Name
form-email = Email address
form-password = Password
form-password-hint = At least 10 characters.
form-language = Language
language-en-US = English
language-pt-BR = Português (Brasil)

## Sign-up

signup-title = Create an account
signup-organization = Organization name
signup-submit = Create the account
signup-closed = This install accepts new users only with an invitation. Ask an admin of your organization for an invitation.
signup-no-user = This install has no user. The operator makes the first user on the server with the command cronchk create-user. Then this user can invite other people.
signup-have-account = Do you have an account? Log in.

## Log-in

login-title = Log in
login-submit = Log in
login-failed = The email address or the password is not correct.
login-no-account = Do you have no account? Sign up.

## Start page for a user

home-hello = Hello, { $name }
home-organizations = Your organizations
home-no-organizations = You are not in an organization.

## Profile

profile-title = Your profile
profile-save = Save
profile-saved = The profile is saved.
profile-password-title = Change the password
profile-current-password = Current password
profile-new-password = New password
profile-password-save = Change the password
profile-password-saved = The password is changed. Your other sessions are closed.
profile-password-wrong = The current password is not correct.

## Form errors

error-input-name = Write a name of 1 to 80 characters.
error-input-email = Write a valid email address.
error-input-password = The password must have 10 characters or more.
error-input-language = Select a language from the list.
error-input-organization = Write an organization name of 1 to 80 characters.
error-email-taken = An account with this email address exists. Log in.

## Organizations

home-new-organization = Create an organization
org-all = All your organizations
org-your-role = Your role: { $role }
org-new-title = Create an organization
org-alert-language = Alert language
org-alert-language-hint = The alerts of this organization use this language.
org-new-submit = Create the organization
org-too-many = You own the maximum number of organizations ({ $limit }).
role-owner = Owner
role-admin = Admin
role-member = Member

## Members

members-title = Members
members-role = Role
members-joined = Since
members-change-role = Change
members-remove = Remove
members-remove-confirm = Remove this member from the organization?
members-leave = Leave
members-leave-confirm = Leave this organization?
members-last-owner = The organization must keep one owner. Make another member an owner first.
members-too-many-owned = This person owns the maximum number of organizations.
members-not-member = This person is not a member.
members-bad-role = Select a role from the list.
members-already-member = This person is a member already.
members-too-many-invitations = The organization has the maximum number of pending invitations (100).
members-invite-title = Invite a person
members-invite-hint = The link is valid for 7 days. Send it to the person yourself.
members-invite = Make an invitation
members-invited = The invitation is ready. Copy the link now: it does not show again.
members-invitation-link = The invitation link:
members-pending = Pending invitations
members-expires = Valid until
members-revoke = Revoke

## Invitation page

invite-title = Invitation
invite-text = You have an invitation to join { $organization }.
invite-role = Role: { $role }
invite-join = Join the organization
invite-other-email = This invitation is for { $email }. Log out, then log in with that email address.
invite-log-in = Log in as { $email } to accept the invitation.
invite-already-member = You are a member of this organization already. Ask an admin to change your role.
invite-email-taken = An account with this email address exists now. Log in to accept the invitation.
invite-sign-up = Create the account and join

## API keys

keys-title = API keys
keys-created = The key is ready. Copy it now: it does not show again.
keys-ping-url = The jobs send their pings to this URL:
keys-env-hint = Give these two values to cronchk.sh init, or set them in the environment of the job:
keys-none = The organization has no API keys.
keys-key = Key
keys-created-at = Created
keys-last-used = Last use
keys-never = Never
keys-revoked-at = Revoked { $time }
keys-revoke = Revoke
keys-revoke-confirm = Revoke this key? Jobs that use it cannot send pings.
keys-new-title = Create a key
keys-name-hint = A name for the key, such as the server that uses it.
keys-create = Create the key
keys-bad-name = Write a key name of 1 to 60 characters.
keys-too-many = The organization has the maximum number of active keys (100). Revoke a key first.

## Job status

job-status-running = Running
job-status-ok = OK
job-status-late = Late
job-status-failed = Failed
job-status-paused = Paused
job-status-new = New
job-status-removed = Removed

## Dashboard

dashboard-total = { $count ->
    [one] { $count } job
   *[other] { $count } jobs
}
dashboard-refresh-hint = { $seconds ->
    [one] The dashboard refreshes every second.
   *[other] The dashboard refreshes every { $seconds } seconds.
}
dashboard-empty = No jobs yet. A job appears when its first ping arrives.
dashboard-empty-keys = Create an API key to send pings.
dashboard-ping-url = The jobs send their pings to this URL:
dashboard-hidden = The table shows the first { $shown } jobs of { $total }.
dashboard-col-job = Job
dashboard-col-status = Status
dashboard-col-last-start = Last start
dashboard-col-deadline = Open runs
dashboard-col-duration = Last duration
dashboard-col-recent = Recent runs
dashboard-ago = { $time } ago
dashboard-start-title = Start: { $time } UTC
dashboard-due-in = due in { $time }
dashboard-late-by = late by { $time }
dashboard-deadline-title = Deadline: { $time } UTC
dashboard-more-open = { $count ->
    [one] { $count } more open run
   *[other] { $count } more open runs
}
dashboard-recent-label = { $count ->
    [one] The last run
   *[other] The last { $count } runs, oldest first
}
dashboard-stale = This data is not current: the last refresh failed. Reload the page.

## Job page

job-expected = Expected duration
job-alarm-limit = Alarm limit
job-alarm-limit-hint = The most Late alarms for one run, the first alarm included.
job-recovery-notice = Recovered alert
job-recovery-notice-hint = Send an alert when the incident of a Late or Failed run closes.
job-yes = on
job-no = off
job-pause = Pause
job-resume = Resume
job-delete = Delete the job
job-delete-confirm = Delete this job and its runs? The alert log stays. A new ping with this name makes a new job.
job-save = Save the settings
job-open-runs = Open runs
job-history = Run history
job-no-runs = This job has no runs.
job-col-run = Run
job-col-started = Started
job-col-deadline = Deadline
job-col-alarms = Alarms
job-col-duration = Duration
job-col-host = Host
job-col-exit-code = Exit code
job-col-message = Message
job-show-message = Show
job-remove-run = Remove
job-remove-run-confirm = Remove this open run? Its alarms stop, and no Recovered alert is sent.
job-newest-runs = Newest runs
job-older-runs = Older runs

## Alert log

alerts-title = Alert log
alerts-size = { $count ->
    [one] The last alert (at most { $limit }).
   *[other] The last { $count } alerts (at most { $limit }).
}
alerts-empty = No alerts yet.
alerts-col-time = Time
alerts-col-kind = Alert
alerts-col-deliveries = Deliveries
alerts-time-title = { $time } UTC
alerts-job-deleted = deleted
alerts-no-deliveries = No channel
alerts-delivery-limited = Not sent: the organization reached its daily delivery limit
alerts-last-error = Last error
alerts-attempts = { $count ->
    [one] { $count } attempt
   *[other] { $count } attempts
}
alerts-kind-late = Late, alarm { $number }
alerts-kind-failed = Failed
alerts-kind-recovered = Recovered
alerts-kind-test = Test
delivery-status-pending = Pending
delivery-status-sent = Sent
delivery-status-failed = Failed

## Providers

provider-telegram = Telegram
provider-slack = Slack
provider-email = Email
provider-whatsapp = WhatsApp
receiver-hint-telegram = a chat ID, such as -1001234567890, or a public channel name, such as @ops_alerts.
receiver-hint-slack = a channel ID, such as C0123456789, or a member ID, such as U0123ABCD.
receiver-hint-email = an email address, such as ops@example.com.
receiver-hint-whatsapp = a phone number in international format, such as +5511912345678.
receiver-hint-other = a receiver in the format of the provider.

## Channels

channels-title = Channels
channels-intro = A channel sends alerts through one provider to a list of receivers.
channels-none = The organization has no channels. Alerts go to no one until you add a channel.
channels-no-providers = This install has no notification providers. The operator adds them in cronchk.toml.
channels-second-type = Add a second channel type. If one provider stops, the alerts still arrive through the other one.
channels-provider = Provider
channels-receivers = Receivers
channels-receivers-hint = Write one receiver on each line, 1 to 20 receivers. Each provider takes:
channels-routing = Routing
channels-state-enabled = Enabled
channels-state-disabled = Disabled
channels-state-default = Default
channels-not-configured = Not configured
channels-default-label = Default channel
channels-default-hint = Jobs with no channels of their own send their alerts to the default channels.
channels-enabled-label = Enabled
channels-enabled-hint = A disabled channel gets no alerts. A test still goes to it.
channels-edit = Change
channels-delete = Delete
channels-delete-confirm = Delete this channel? Jobs that use it stop sending alerts to it.
channels-test = Send a test
channels-new-title = Add a channel
channels-create = Add the channel
channels-edit-title = Change the channel
channels-save = Save
channels-created = The channel is added.
channels-changed = The channel is changed.
channels-deleted = The channel is deleted.
channels-tested = The test alert is in the queue. The alert log shows the result for each receiver.
channels-test-no-provider = This install does not configure the provider of this channel. The test cannot go.
channels-provider-missing = This install does not configure the provider { $provider }. Select a provider from the list.
channels-bad-name = Write a channel name of 1 to 60 characters.
channels-name-taken = A channel with this name exists. Write a different name.
channels-too-many = { $limit ->
    [one] The organization has 1 channel, the limit of this install. Delete a channel that you do not use.
   *[other] The organization has { $limit } channels, the limit of this install. Delete a channel that you do not use.
}
channels-test-delivery-limit = { $limit ->
    [one] This test would pass the daily delivery limit of the organization: 1 delivery in 24 hours. The test cannot go. Try again later.
   *[other] This test would pass the daily delivery limit of the organization: { $limit } deliveries in 24 hours. The test cannot go. Try again later.
}
channels-bad-provider = Select a provider from the list.
channels-no-receivers = Write at least one receiver.
channels-too-many-receivers = A channel can have at most { $limit } receivers.
channels-bad-receiver = Line { $line }: “{ $receiver }” is not a valid receiver. Write { $hint }
channels-not-allowed = Not allowed
channels-test-not-allowed = This install does not allow the provider of this channel. The test cannot go.
channels-test-no-receiver = No receiver of this channel can get alerts yet: each one did not confirm, or its domain is not allowed. The test cannot go.
channels-provider-not-allowed = This install does not allow the provider { $provider }. Select a provider from the list.
channels-bad-domain = Line { $line }: the domain of “{ $receiver }” is not allowed on this install. Write an address at { $domains }.
channels-confirm-hint = Email and WhatsApp receivers get alerts only after they confirm. Each new receiver gets a message with a link (email) or a code (WhatsApp). The person with the phone number gives you the code: write it next to the receiver.
channels-confirmation-sent = The confirmation message is sent.
channels-receiver-confirmed = The receiver is confirmed. It gets the alerts from now on.
channels-confirmations-sent = { $count ->
    [one] A confirmation message went to 1 receiver. It gets alerts after it confirms.
   *[other] Confirmation messages went to { $count } receivers. Each one gets alerts after it confirms.
}
channels-confirmations-unsent = { $count ->
    [one] 1 receiver got no confirmation message. Send it again later.
   *[other] { $count } receivers got no confirmation message. Send them again later.
}
channels-confirmation-failed = The provider did not accept the confirmation message. Try again later.
channels-code-wrong = The code is not correct. Write the 6 digits of the last message.
channels-code-expired = This code does not work any more. Send a new confirmation message.
channels-code-blocked = This receiver had too many wrong codes. Try again after 24 hours.
receiver-confirmed = Confirmed
receiver-waiting = Not confirmed: message sent { $time }
receiver-not-sent = Not confirmed: no message
receiver-domain-not-allowed = Domain not allowed
confirm-send = Send a confirmation
confirm-code-label = Code
confirm-code-submit = Confirm

## Settings

settings-title = Settings
settings-save = Save
settings-saved = The settings are saved.
settings-owner-only = Only an owner can change these settings.
settings-providers-title = Notification providers
settings-providers-hint = The engine tests the settings of each provider when it starts. The operator finds the details in the server log.
settings-provider-status = Status
settings-provider-ok = Works
settings-provider-failed = Does not work
settings-provider-timeout = No answer in time
settings-provider-pending = Not tested yet
settings-checked-at = Tested { $time }
settings-test-title = Send a test message
settings-test-hint = The message goes at once through the provider. It does not go in the alert log.
settings-receiver = Receiver
settings-test-send = Send the test
settings-test-sent = The provider accepted the test message.
settings-test-failed = The provider did not accept the test message: { $error }
settings-test-timeout = The provider did not answer in { $seconds } seconds. The message can still arrive.
settings-test-bad-receiver = The receiver is not valid. Write { $hint }
settings-test-bad-domain = The domain of this email address is not allowed on this install. Write an address at { $domains }.
settings-test-not-confirmed = This receiver did not confirm the alerts of this organization. Add it to a channel and confirm it, then send the test.

## Job routing

job-channels = Channels
job-channels-none = This organization has no channels yet.
job-channels-create = Create a channel
job-channels-hint = With no channel selected, the alerts of this job go to the default channels: { $channels }.
job-channels-hint-no-default = With no channel selected, the alerts of this job go to the default channels. This organization has no enabled default channel.
job-channel-default = default
job-channel-off = off
job-channels-save = Save the channels
job-channels-invalid = The channels did not change: a selected channel does not exist any more, or the selection has more than 50 channels.
job-channels-all-off = Each channel of this job is off: its alerts go nowhere. Turn a channel on, or select another channel.

## Receiver confirmation page (the link in a confirmation email)

confirm-title = Confirm the alerts
confirm-text = The organization { $organization } wants to send its cronchk alerts to { $receiver }.
confirm-hint = Confirm only if you want these alerts. If you do not, close this page: no alert goes to this address.
confirm-button = Confirm
confirm-done = { $receiver } is confirmed. It gets the alerts of { $organization } from now on.
confirm-invalid = This link does not work. It ended, or a newer message replaced it: use the link in the newest message, or ask the organization to send a new one.
