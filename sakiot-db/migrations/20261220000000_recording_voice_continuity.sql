-- Only new fragments can establish continuity across an interrupted recording.
-- The digest is scoped to a guild and participant. Never persist the raw
-- Discord voice session ID or publish it in the recording manifest.
SET LOCAL lock_timeout = '5s';
ALTER TABLE audio_files ADD COLUMN voice_session_hash bytea;
