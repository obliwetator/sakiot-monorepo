-- Every recording belongs to a logical session. 20260712000000 gave the older
-- recordings one and left the column nullable only so a draining bot from
-- before it could keep inserting during that rollout; every bot since v1.0.9
-- sets it. The dashboard's per-file player, the only reader of a recording
-- without a session, is gone, so the column is now required and the foreign
-- key that migration added as NOT VALID is validated.
--
-- A stamp records the session of the recording it points at. One production
-- stamp, written during the v1.0.11 rollout, has a recording but no session;
-- it takes its recording's.

SET lock_timeout = '5s';

UPDATE public.stamps s
   SET recording_session_id = f.recording_session_id
  FROM public.audio_files f
 WHERE f.id = s.audio_file_id
   AND s.recording_session_id IS NULL;

ALTER TABLE public.audio_files
    VALIDATE CONSTRAINT audio_files_recording_session_id_fkey;

ALTER TABLE public.audio_files
    ALTER COLUMN recording_session_id SET NOT NULL;

COMMENT ON COLUMN public.audio_files.recording_session_id IS
    'Logical recording session this channel-bound physical fragment belongs to.';
