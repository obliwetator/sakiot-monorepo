-- One-off: deletes the rows bots up to 1.17 added to voice_connection_events
-- each minute they were in no call (outcome `not_connected`), nearly the whole
-- table, and returns their space to the disk.
--
--   psql -X -d <db> -f purge-idle-voice-events.sql
--
-- Run it as the table's owner, and only once every bot on the database runs a
-- release that stopped adding these rows. The check below notices an older bot
-- only if it was idle in the last ten minutes.
--
-- A row that says more than "nobody was here" stays. VACUUM FULL locks the
-- table while it copies the few rows left; with the lock timeout the script
-- gives up rather than hold up the bot and the web server. If that happens the
-- rows are gone already: run it again to return the space.

\set ON_ERROR_STOP on
SET lock_timeout = '5s';

\echo 'Before:'
SELECT count(*) FILTER (WHERE outcome = 'not_connected') AS idle_rows,
       count(*) FILTER (WHERE outcome <> 'not_connected') AS other_rows,
       pg_size_pretty(pg_total_relation_size('public.voice_connection_events')) AS size
  FROM public.voice_connection_events;

BEGIN;

DO $$
BEGIN
    IF EXISTS (
        SELECT FROM public.voice_connection_events
         WHERE outcome = 'not_connected'
           AND completed_at > now() - interval '10 minutes'
    ) THEN
        RAISE EXCEPTION 'a running bot still records idle teardowns'
            USING HINT = 'Deploy a release without them first, then wait ten minutes.';
    END IF;
END
$$;

DELETE FROM public.voice_connection_events
 WHERE outcome = 'not_connected'
   AND from_channel_id IS NULL
   AND to_channel_id IS NULL
   AND error IS NULL
   AND fallback_outcome IS NULL
   AND fallback_error IS NULL
   AND NOT jsonb_path_exists(population_snapshot, '$[*] ? (@.human_count > 0)');

COMMIT;

VACUUM (FULL, ANALYZE) public.voice_connection_events;

\echo 'After:'
SELECT count(*) FILTER (WHERE outcome = 'not_connected') AS idle_rows,
       count(*) FILTER (WHERE outcome <> 'not_connected') AS other_rows,
       pg_size_pretty(pg_total_relation_size('public.voice_connection_events')) AS size
  FROM public.voice_connection_events;
