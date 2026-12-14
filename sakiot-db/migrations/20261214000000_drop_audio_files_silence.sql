-- `silence` marked a recording whose per-file silence-free copy existed. The
-- per-file silence removal job was its only writer (`UPDATE audio_files SET
-- silence=true`), and dd83769 removed it with the per-file player, released in
-- v1.17.0; silence removal works on whole sessions since. Nothing reads or
-- writes the column, and production runs no release older than v1.17.0, so
-- rolling production back below v1.17.0 after this needs the column back.
--
-- live_audio_files selects af.*, so it is recreated unchanged around the drop,
-- and the audio_files realtime trigger names the column, so it is recreated
-- without it. Dropping the column is quick but needs an exclusive lock on
-- audio_files, which the recorder writes constantly; give up rather than queue
-- every recorder write behind it.
--
-- `cargo dev fixtures sync --source production` maps columns by position and
-- refuses an export with more columns than the destination, so it fails until
-- the release carrying this migration reaches production; sync from staging
-- meanwhile.
SET lock_timeout = '5s';

DROP VIEW public.live_audio_files;
DROP TRIGGER realtime_update ON public.audio_files;

ALTER TABLE public.audio_files DROP COLUMN silence;

-- The recordings still being written: unfinished, with a recorder actor and
-- an owner instance that both heartbeat, and the instance not stopped. Every
-- liveness check reads this view; a view is inlined into each query, which a
-- function with subqueries is not. 120 s is heartbeat::STALE_AFTER_SECONDS.
-- The recorder row names the instance it runs in, the file's owner.
CREATE VIEW public.live_audio_files AS
SELECT af.*
  FROM public.audio_files af
 WHERE af.end_ts IS NULL
   AND af.reaped IS FALSE
   AND EXISTS (
        SELECT 1
          FROM public.recorder_heartbeats rh
          JOIN public.bot_instances bi ON bi.instance_id = rh.owner_instance_id
         WHERE rh.recorder_id = af.recorder_id
           AND rh.owner_instance_id = af.recording_owner_instance_id
           AND rh.heartbeat_at > now() - interval '120 seconds'
           AND bi.heartbeat_at > now() - interval '120 seconds'
           AND bi.state <> 'stopped'
   );

-- audio_files: finalization, reaping and moves between sessions; never the
-- recording heartbeat alone.
CREATE TRIGGER realtime_update
    AFTER UPDATE ON public.audio_files
    FOR EACH ROW
    WHEN ((OLD.end_ts, OLD.reaped, OLD.channel_id,
           OLD.recording_session_id, OLD.segment_index, OLD.file_name)
          IS DISTINCT FROM
          (NEW.end_ts, NEW.reaped, NEW.channel_id,
           NEW.recording_session_id, NEW.segment_index, NEW.file_name))
    EXECUTE FUNCTION public.realtime_audio_files();

RESET lock_timeout;
