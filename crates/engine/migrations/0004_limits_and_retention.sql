-- Limits for each organization and retention (security F03).

-- The deliveries of an organization by time: the daily delivery limit counts
-- the deliveries of the last 24 hours.
CREATE INDEX deliveries_organization_created ON deliveries (organization_id, created_at);

-- The fair claim of the dispatcher: the pending deliveries of each provider
-- and organization by time (a skip scan finds the organizations with due
-- deliveries; then it reads the first few of each one), and the deliveries
-- with a lease (the deliveries in flight of each organization).
CREATE INDEX deliveries_pending_organization ON deliveries (provider, organization_id, next_attempt_at, id)
    WHERE status = 'pending';
CREATE INDEX deliveries_leased ON deliveries (provider, organization_id)
    WHERE status = 'pending' AND lease_until IS NOT NULL;

-- Alerts by time, and closed runs by end time: the retention task finds the
-- old rows with these indexes.
CREATE INDEX alerts_created ON alerts (created_at);
CREATE INDEX runs_ended ON runs (ended_at) WHERE ended_at IS NOT NULL;

-- True when the daily delivery limit of the organization stopped the alert:
-- then it has no deliveries, and the alert log tells why.
ALTER TABLE alerts ADD COLUMN delivery_limited boolean NOT NULL DEFAULT false;

-- The time when the retention task first found that no channel of the
-- organization has the receiver. NULL while a channel has it. The task
-- deletes the row `retention_days` after this time, so that a receiver that
-- comes back soon needs no new confirmation.
ALTER TABLE receiver_confirmations ADD COLUMN unused_since timestamptz;
