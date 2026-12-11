-- The initial cronchk schema.
-- PLAN.md, "Run state rules", gives the meaning of the run states.

CREATE TABLE organizations (
    id         bigserial PRIMARY KEY,
    -- 1 to 40 characters: lowercase letters, digits and single hyphens
    -- between them. No hyphen at the start or at the end.
    slug       text        NOT NULL UNIQUE
                           CHECK (slug ~ '^[a-z0-9]([a-z0-9-]{0,38}[a-z0-9])?$' AND slug !~ '--'),
    name       text        NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
    -- The language of the alerts of the organization.
    language   text        NOT NULL DEFAULT 'en-US' CHECK (language IN ('en-US', 'pt-BR')),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE users (
    id            bigserial PRIMARY KEY,
    email         text        NOT NULL UNIQUE CHECK (email = lower(email)),
    name          text        NOT NULL DEFAULT '',
    password_hash text        NOT NULL,
    language      text        NOT NULL DEFAULT 'en-US' CHECK (language IN ('en-US', 'pt-BR')),
    created_at    timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE memberships (
    organization_id bigint      NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    user_id         bigint      NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    role            text        NOT NULL CHECK (role IN ('owner', 'admin', 'member')),
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, user_id)
);
CREATE INDEX memberships_user ON memberships (user_id);

CREATE TABLE invitations (
    id              bigserial PRIMARY KEY,
    organization_id bigint      NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    email           text        NOT NULL CHECK (email = lower(email)),
    role            text        NOT NULL CHECK (role IN ('admin', 'member')),
    -- SHA-256 of the token in the link. The token itself is not stored.
    token_hash      bytea       NOT NULL UNIQUE,
    invited_by      bigint      REFERENCES users (id) ON DELETE SET NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    expires_at      timestamptz NOT NULL,
    accepted_at     timestamptz
);
CREATE INDEX invitations_organization ON invitations (organization_id);
-- One pending invitation for each email in an organization. A new invitation
-- replaces the old one.
CREATE UNIQUE INDEX invitations_pending ON invitations (organization_id, email)
    WHERE accepted_at IS NULL;
CREATE INDEX invitations_invited_by ON invitations (invited_by);

CREATE TABLE sessions (
    -- SHA-256 of the token in the cookie. The token itself is not stored.
    token_hash bytea       PRIMARY KEY,
    user_id    bigint      NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL
);
CREATE INDEX sessions_user ON sessions (user_id);
CREATE INDEX sessions_expiry ON sessions (expires_at);

CREATE TABLE api_keys (
    id              bigserial PRIMARY KEY,
    organization_id bigint      NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    name            text        NOT NULL CHECK (length(name) BETWEEN 1 AND 60),
    -- The first characters of the key, to show in the webapp.
    prefix          text        NOT NULL,
    -- SHA-256 of the key. The key itself is not stored.
    key_hash        bytea       NOT NULL UNIQUE,
    created_by      bigint      REFERENCES users (id) ON DELETE SET NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    last_used_at    timestamptz,
    revoked_at      timestamptz
);
CREATE INDEX api_keys_organization ON api_keys (organization_id);
CREATE INDEX api_keys_created_by ON api_keys (created_by);

CREATE TABLE jobs (
    id                        bigserial PRIMARY KEY,
    organization_id           bigint      NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    name                      text        NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    status                    text        NOT NULL DEFAULT 'new'
                                          CHECK (status IN ('new', 'running', 'ok', 'late', 'failed')),
    paused                    boolean     NOT NULL DEFAULT false,
    -- The maximum number of Late alarms for one run, the first alarm included.
    alarm_limit               integer     NOT NULL DEFAULT 3 CHECK (alarm_limit BETWEEN 1 AND 10),
    -- Send a Recovered alert when an incident closes.
    recovery_notice           boolean     NOT NULL DEFAULT true,
    -- The expected duration of the last start.
    expected_duration_seconds integer     NOT NULL DEFAULT 0 CHECK (expected_duration_seconds >= 0),
    created_at                timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, name),
    -- For the foreign keys that keep job links in one organization.
    UNIQUE (organization_id, id)
);

CREATE TABLE runs (
    -- The run number. "Earlier" and "later" compare this column.
    id                        bigserial PRIMARY KEY,
    -- A copy of the organization of the job, for the keys that keep links in
    -- one organization.
    organization_id           bigint      NOT NULL,
    job_id                    bigint      NOT NULL,
    -- The run name that the client sends, or a name that the engine makes.
    run_id                    text        NOT NULL CHECK (length(run_id) BETWEEN 1 AND 100),
    state                     text        NOT NULL
                                          CHECK (state IN ('running', 'late', 'ok', 'failed', 'removed')),
    started_at                timestamptz NOT NULL DEFAULT now(),
    expected_duration_seconds integer     NOT NULL CHECK (expected_duration_seconds >= 0),
    grace_seconds             integer     NOT NULL DEFAULT 0 CHECK (grace_seconds >= 0),
    deadline                  timestamptz NOT NULL,
    -- An open run has no end time.
    ended_at                  timestamptz,
    -- success: its own success. later_success: the success of a later run.
    end_reason                text        CHECK (end_reason IN ('success', 'later_success', 'fail', 'removed')),
    host                      text        NOT NULL DEFAULT '',
    tags                      text[]      NOT NULL DEFAULT '{}',
    message                   text        NOT NULL DEFAULT '',
    exit_code                 integer,
    metadata                  jsonb,
    -- The number of Late alarms written for this run.
    alarm_count               integer     NOT NULL DEFAULT 0 CHECK (alarm_count >= 0),
    last_alarm_at             timestamptz,
    next_alarm_at             timestamptz,
    -- The time when the incident of a Late or Failed run closed.
    incident_resolved_at      timestamptz,
    UNIQUE (job_id, run_id),
    -- For the foreign keys that keep the run of an alert in the organization
    -- and in the job of the alert.
    UNIQUE (organization_id, id),
    UNIQUE (job_id, id),
    FOREIGN KEY (organization_id, job_id) REFERENCES jobs (organization_id, id) ON DELETE CASCADE,
    -- A Running run is open. OK, Failed and Removed runs are closed.
    -- A Late run can be open or closed.
    CHECK (state <> 'running' OR ended_at IS NULL),
    CHECK (state NOT IN ('ok', 'failed', 'removed') OR ended_at IS NOT NULL),
    CHECK ((ended_at IS NULL) = (end_reason IS NULL)),
    -- The end reason agrees with the state.
    CHECK (
        (state IN ('running', 'late') AND end_reason IS NULL)
        OR (state IN ('ok', 'late') AND end_reason IN ('success', 'later_success'))
        OR (state = 'failed' AND end_reason = 'fail')
        OR (state = 'removed' AND end_reason = 'removed')
    ),
    -- A Running run has no alarms and no incident.
    CHECK (
        state <> 'running'
        OR (alarm_count = 0 AND last_alarm_at IS NULL AND next_alarm_at IS NULL
            AND incident_resolved_at IS NULL)
    ),
    -- A closed run has no next alarm.
    CHECK (ended_at IS NULL OR next_alarm_at IS NULL),
    -- An OK run never had an incident.
    CHECK (state <> 'ok' OR incident_resolved_at IS NULL),
    -- A closed Late or Removed run that had alarms has a resolved incident.
    CHECK (
        ended_at IS NULL OR state NOT IN ('late', 'removed')
        OR alarm_count = 0 OR incident_resolved_at IS NOT NULL
    )
);
-- Running runs, by deadline: the checker finds overdue runs.
CREATE INDEX runs_due ON runs (deadline) WHERE state = 'running';
-- Open Late runs, by next alarm time: the checker finds due repeat alarms.
CREATE INDEX runs_repeat ON runs (next_alarm_at) WHERE state = 'late' AND ended_at IS NULL;
-- Open runs of a job, in run number order.
CREATE INDEX runs_open ON runs (job_id, id) WHERE ended_at IS NULL;
-- Failed runs with an open incident.
CREATE INDEX runs_failed_incident ON runs (job_id, id)
    WHERE state = 'failed' AND incident_resolved_at IS NULL;
-- Run history of a job, newest first.
CREATE INDEX runs_history ON runs (job_id, id DESC);

CREATE TABLE channels (
    id              bigserial PRIMARY KEY,
    organization_id bigint      NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    name            text        NOT NULL CHECK (length(name) BETWEEN 1 AND 60),
    -- The provider kind, such as telegram. The provider catalog checks it.
    provider        text        NOT NULL,
    receivers       text[]      NOT NULL CHECK (cardinality(receivers) BETWEEN 1 AND 20),
    -- Jobs with no channels of their own use the default channels.
    is_default      boolean     NOT NULL DEFAULT true,
    enabled         boolean     NOT NULL DEFAULT true,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (organization_id, name),
    -- For the foreign keys that keep channel links in one organization.
    UNIQUE (organization_id, id)
);

-- The channels of a job. The job and the channel must be in the same organization.
CREATE TABLE job_channels (
    organization_id bigint NOT NULL,
    job_id          bigint NOT NULL,
    channel_id      bigint NOT NULL,
    PRIMARY KEY (job_id, channel_id),
    FOREIGN KEY (organization_id, job_id) REFERENCES jobs (organization_id, id) ON DELETE CASCADE,
    FOREIGN KEY (organization_id, channel_id) REFERENCES channels (organization_id, id) ON DELETE CASCADE
);
CREATE INDEX job_channels_channel ON job_channels (channel_id);

-- The job and the run of an alert must be in the organization of the alert,
-- and the run must be a run of that job.
-- The alert log stays when its job is deleted: job_id and run_number become NULL.
CREATE TABLE alerts (
    id              bigserial PRIMARY KEY,
    organization_id bigint      NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    job_id          bigint,
    -- The run number of the run that caused the alert.
    run_number      bigint,
    kind            text        NOT NULL CHECK (kind IN ('late', 'failed', 'recovered', 'test')),
    -- For a Late alarm: 1 for the first alarm, 2 for the first repeat, and so on.
    alarm_number    integer     CHECK (alarm_number >= 1),
    -- The values that the alert text uses, at the time of the alert.
    details         jsonb       NOT NULL DEFAULT '{}',
    created_at      timestamptz NOT NULL DEFAULT now(),
    -- Only a Late alarm has an alarm number.
    CHECK ((kind = 'late') = (alarm_number IS NOT NULL)),
    UNIQUE (organization_id, id),
    FOREIGN KEY (organization_id, job_id) REFERENCES jobs (organization_id, id)
        ON DELETE SET NULL (job_id),
    -- This key always applies, because organization_id is never NULL. It
    -- clears run_number when the run is deleted.
    FOREIGN KEY (organization_id, run_number) REFERENCES runs (organization_id, id)
        ON DELETE SET NULL (run_number),
    -- This key only checks the link to the job. The key above clears
    -- run_number before this check runs at the end of the statement.
    FOREIGN KEY (job_id, run_number) REFERENCES runs (job_id, id)
);
CREATE INDEX alerts_organization ON alerts (organization_id, id DESC);
CREATE INDEX alerts_job ON alerts (job_id, id DESC);
CREATE INDEX alerts_run ON alerts (run_number);

-- The alert and the channel of a delivery must be in the same organization.
CREATE TABLE deliveries (
    id              bigserial PRIMARY KEY,
    organization_id bigint      NOT NULL,
    alert_id        bigint      NOT NULL,
    channel_id      bigint,
    -- A copy of the channel name and provider, for the alert log after a channel is deleted.
    channel_name    text        NOT NULL,
    provider        text        NOT NULL,
    receiver        text        NOT NULL,
    status          text        NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'sent', 'failed')),
    attempts        integer     NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    -- A dispatcher that claims the delivery owns it until this time.
    lease_until     timestamptz,
    last_error      text        NOT NULL DEFAULT '',
    sent_at         timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    -- Only a sent delivery has a send time.
    CHECK ((status = 'sent') = (sent_at IS NOT NULL)),
    FOREIGN KEY (organization_id, alert_id) REFERENCES alerts (organization_id, id)
        ON DELETE CASCADE,
    FOREIGN KEY (organization_id, channel_id) REFERENCES channels (organization_id, id)
        ON DELETE SET NULL (channel_id)
);
-- Pending deliveries, by next attempt time: the dispatcher finds due deliveries.
CREATE INDEX deliveries_due ON deliveries (next_attempt_at) WHERE status = 'pending';
CREATE INDEX deliveries_alert ON deliveries (alert_id);
CREATE INDEX deliveries_channel ON deliveries (channel_id);
