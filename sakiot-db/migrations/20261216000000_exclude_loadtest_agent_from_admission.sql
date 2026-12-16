-- The web harness heartbeats as loadtest-agent-<port> to keep fixture
-- recordings live. Its NULL admission flag also lets recovery recognize
-- those sessions without a Discord voice lease. Keep that liveness contract
-- while excluding the simulator from incumbent detection and elections.
SET LOCAL lock_timeout = '5s';

CREATE OR REPLACE VIEW eligible_bot_instances AS
SELECT instance_id, grpc_address, coalesce(activated_at, started_at) AS active_since
FROM bot_instances
WHERE state = 'active' AND role = 'active'
  AND heartbeat_at > now() - interval '120 seconds'
  AND (accepting_work IS TRUE OR
       (accepting_work IS NULL AND instance_id !~ '^loadtest-agent-[0-9]+$'));
