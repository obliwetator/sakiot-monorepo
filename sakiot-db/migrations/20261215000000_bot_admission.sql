-- The old process only understands active/draining/stopped. Keep those states
-- and distinguish a legacy row (NULL) from a warming process (false).
SET LOCAL lock_timeout = '5s';
ALTER TABLE bot_instances
    ADD COLUMN accepting_work boolean,
    ADD COLUMN activated_at timestamptz,
    ADD COLUMN release_id text,
    ADD COLUMN image_revision text,
    ADD COLUMN pod_name text;

CREATE VIEW eligible_bot_instances AS
SELECT instance_id, grpc_address, coalesce(activated_at, started_at) AS active_since
FROM bot_instances
WHERE state = 'active' AND role = 'active'
  AND (accepting_work IS TRUE OR accepting_work IS NULL)
  AND heartbeat_at > now() - interval '120 seconds';

-- Guild ownership outlives admission. An existing call may still be served by
-- an admitted process that is draining or has temporarily lost readiness.
CREATE VIEW live_voice_owners AS
SELECT v.guild_id, v.owner_instance_id, b.grpc_address
FROM voice_session_leases v JOIN bot_instances b ON b.instance_id = v.owner_instance_id
WHERE b.state IN ('active', 'draining')
  AND (b.accepting_work IS NULL OR b.activated_at IS NOT NULL)
  AND b.heartbeat_at > now() - interval '120 seconds'
  AND v.heartbeat_at > now() - interval '120 seconds';

CREATE TABLE discord_interaction_claims (
    interaction_id bigint PRIMARY KEY,
    claimed_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX discord_interaction_expiry ON discord_interaction_claims (claimed_at);
