-- Receiver confirmations (security F02). With `signup = "open"`, an email or
-- WhatsApp receiver gets the alerts of an organization only after it
-- confirms. A receiver with no row, or with no confirmation time, is not
-- confirmed. One row for each organization, provider and receiver: a
-- receiver confirms the alerts of one organization, not of the install.

CREATE TABLE receiver_confirmations (
    organization_id bigint      NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    provider        text        NOT NULL CHECK (provider IN ('email', 'whatsapp')),
    -- The receiver in the form that the delivery routing compares: an email
    -- address in lowercase, a phone number in its normal form.
    receiver        text        NOT NULL CHECK (length(receiver) BETWEEN 1 AND 320),
    -- SHA-256 of the secret of the last confirmation message: the token in
    -- the link (email) or the code (WhatsApp). The secret itself is not
    -- stored. NULL when no message was sent, or when the send failed.
    token_hash      bytea,
    -- The time of the last confirmation message, and the end of its secret.
    sent_at         timestamptz,
    expires_at      timestamptz,
    -- Wrong WhatsApp codes since `failed_since` (the first wrong code of a
    -- period of 24 hours). At 5, no code of this receiver works until the
    -- period ends. A new message does not change these columns, so that a
    -- new code does not give new tries.
    failed_attempts integer     NOT NULL DEFAULT 0 CHECK (failed_attempts >= 0),
    failed_since    timestamptz,
    confirmed_at    timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, provider, receiver),
    -- A secret always has its send time and its end.
    CHECK ((token_hash IS NULL) = (sent_at IS NULL)),
    CHECK ((token_hash IS NULL) = (expires_at IS NULL))
);
-- The link of an email finds its row by the token hash. A WhatsApp code is
-- short, so two rows can have the same code: the code is checked with the
-- row of its receiver.
CREATE UNIQUE INDEX receiver_confirmations_token ON receiver_confirmations (token_hash)
    WHERE provider = 'email';
