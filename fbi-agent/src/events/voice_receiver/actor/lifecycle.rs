//! Recording lifecycle: speaking-state driven writer creation, per-tick audio
//! writes, heartbeats, and finalization (including the database bookkeeping
//! that goes with each step).

use std::{collections::HashMap, fs::File, io::BufWriter, sync::atomic::Ordering};

use sakiot_peaks::FramePeak;
use serenity::model::{guild::Member, id::UserId};
use sha2::{Digest, Sha256};
use tracing::{debug, error, info, warn};

use super::{RecorderActor, VoicePacket, timestamp};
use crate::cast::ToI64;
use crate::events::ogg_opus_writer::OggOpusWriter;
use crate::events::recording_writer::RecordingWriter;
use crate::events::voice_receiver::{
    recordings::RemapOutcome,
    state::{RecordingFinalizeReason, UserRecording, VoiceEventType},
};

/// A recording row that failed to finalize, kept for a retry.
pub(super) struct Unfinalized {
    pub(super) audio_file_id: i64,
    pub(super) file_name: String,
    pub(super) duration_ms: i64,
    pub(super) finalize_reason_id: i32,
}

impl RecorderActor {
    pub(super) async fn handle_speaking_state_update(&mut self, user_id: Option<u64>, ssrc: u32) {
        debug!(
            "Speaking state update: user {:?} has SSRC {}",
            user_id, ssrc
        );

        let Some(user_id) = user_id else {
            error!("No user_id in SpeakingStateUpdate");
            return;
        };

        if self.recordings.remap_bot(user_id, ssrc) {
            return;
        }

        // An excluded channel must never open a new writer, even if a speaker's
        // state event races the once-per-second policy check. Remember the
        // speaker instead: Discord does not repeat a speaking update while an
        // utterance continues, so the writer has to be reopened on resume.
        if self.policy.remember_speaker(user_id, ssrc) {
            debug!(
                guild_id = self.guild_id.get(),
                channel_id = self.channel_id.get(),
                user_id,
                ssrc,
                "speaker remembered while recording is suspended by policy"
            );
            return;
        }

        match self.recordings.remap_active_user(user_id, ssrc) {
            RemapOutcome::AlreadyActive => {
                debug!("Writer already active for ssrc {}", ssrc);
                return;
            }
            RemapOutcome::Remapped { from, to } => {
                info!(
                    "Remapped active writer for user {} from ssrc {} to {}",
                    user_id, from, to
                );
                return;
            }
            RemapOutcome::NotActive | RemapOutcome::Stale => {}
        }

        let Some(member) = self.resolve_member(user_id).await else {
            return;
        };

        if member.user.bot && !super::super::RECORDS_BOTS {
            self.recordings.insert_bot(user_id, ssrc);
            return;
        }

        if self.recordings.has_active_ssrc(ssrc) {
            debug!("Writer already active for ssrc {}", ssrc);
            return;
        }

        self.open_user_recording(user_id, ssrc, &member).await;
    }

    pub(super) async fn resolve_member(&self, user_id: u64) -> Option<Member> {
        let guild = match self.env.cache.guild(self.guild_id) {
            Some(guild) => guild.to_owned(),
            None => {
                error!("Guild {} not in cache", self.guild_id);
                return None;
            }
        };

        if let Some(member) = guild.members.get(&UserId::new(user_id)).cloned() {
            return Some(member);
        }

        match self
            .env
            .http
            .get_member(self.guild_id, UserId::new(user_id))
            .await
        {
            Ok(member) => Some(member),
            Err(err) => {
                error!("Failed to get member: {}", err);
                None
            }
        }
    }

    pub(super) async fn open_user_recording(&mut self, user_id: u64, ssrc: u32, member: &Member) {
        if !self.lease_valid() {
            return;
        }
        info!("New writer for ssrc {}", ssrc);
        let now = chrono::Utc::now();

        let recording_handle = match self.create_recording(now, user_id).await {
            Ok(handle) => handle,
            Err(crate::database::DbError::RecordingExcluded) => {
                debug!(
                    guild_id = self.guild_id.get(),
                    channel_id = self.channel_id.get(),
                    "recording excluded by guild policy"
                );
                return;
            }
            Err(crate::database::DbError::RecordingOptedOut) => {
                debug!(
                    guild_id = self.guild_id.get(),
                    user_id, ssrc, "not recording: the user opted out"
                );
                self.opted_out.remember(user_id, ssrc);
                return;
            }
            Err(_) => {
                error!("Failed to create recording path for ssrc {}", ssrc);
                return;
            }
        };

        let file = match File::create(format!("{}.ogg", recording_handle.path)) {
            Ok(file) => file,
            Err(err) => {
                error!("Failed to create file for ssrc {}: {}", ssrc, err);
                self.metrics
                    .track_writer_setup_failure(&self.guild_metrics, &self.channel_metrics);
                self.mark_recording_setup_failed(
                    recording_handle.audio_file_id,
                    RecordingFinalizeReason::FileCreate,
                )
                .await;
                return;
            }
        };

        let audio = match OggOpusWriter::new(BufWriter::new(file), ssrc, 0) {
            Ok(writer) => writer,
            Err(err) => {
                error!("Failed to init OggOpusWriter for ssrc {}: {}", ssrc, err);
                self.metrics
                    .track_writer_setup_failure(&self.guild_metrics, &self.channel_metrics);
                self.mark_recording_setup_failed(
                    recording_handle.audio_file_id,
                    RecordingFinalizeReason::WriterInit,
                )
                .await;
                return;
            }
        };

        let peaks_path =
            sakiot_paths::DataRoots::from_env().peaks_path(&recording_handle.file_name);
        let peaks_file = peaks_path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| File::create(&peaks_path))
            .map(BufWriter::new);
        let mut writer = RecordingWriter::new(audio, peaks_path, peaks_file);
        report_peaks_failure(&self.metrics, &mut writer, &recording_handle.file_name);

        let initial_silence_frames =
            super::super::pause::silence_frames_for_gap_ms(recording_handle.initial_silence_ms);
        if initial_silence_frames > 0
            && let Err(err) = writer.write_silence(initial_silence_frames)
        {
            error!(
                user_id,
                ssrc,
                initial_silence_frames,
                "Failed to write logical-fragment leading silence: {}",
                err
            );
            self.metrics
                .track_writer_setup_failure(&self.guild_metrics, &self.channel_metrics);
            self.mark_recording_setup_failed(
                recording_handle.audio_file_id,
                RecordingFinalizeReason::WriterInit,
            )
            .await;
            return;
        }

        self.recordings.insert_active(
            user_id,
            ssrc,
            UserRecording {
                writer,
                audio_file_id: recording_handle.audio_file_id,
                recording_session_id: recording_handle.recording_session_id,
                file_name: recording_handle.file_name,
                start_time: recording_handle.start_time,
                user_id,
                ssrc,
            },
        );
        self.opted_out.forget(user_id);

        crate::database::user_names::observe(
            &self.pool,
            self.guild_id.get(),
            &member.user,
            Some(member),
        )
        .await;

        self.metrics.track_recording_started(
            &self.guild_metrics,
            &self.channel_metrics,
            self.guild_id.get(),
            self.channel_id.get(),
            user_id,
        );

        self.insert_receiver_voice_event(
            user_id,
            ssrc,
            VoiceEventType::WriterOpen,
            "Writer opened",
        )
        .await;

        info!("1 file created for ssrc: {}", ssrc);
    }

    pub(super) async fn handle_voice_tick(
        &mut self,
        at_ms: i64,
        packets: Vec<VoicePacket>,
        silence_ticks: u32,
    ) {
        self.refresh_recording_policy(at_ms).await;
        // Belt and braces: a writer opened in the window before the first
        // policy check must not receive audio once the channel is excluded.
        if !self.lease_valid() || self.policy.is_suspended() {
            return;
        }
        let packet_map: HashMap<u32, VoicePacket> = packets
            .into_iter()
            .filter(|packet| !packet.opus.is_empty())
            .map(|packet| (packet.ssrc, packet))
            .collect();
        let active_ssrcs = self.recordings.active_non_bot_ssrcs();
        let mut failed_ssrcs = Vec::new();

        for ssrc in active_ssrcs {
            let Some(recording) = self.recordings.active_get_mut(ssrc) else {
                continue;
            };
            let packet = packet_map.get(&ssrc);
            if packet.is_some() {
                self.stats
                    .last_voice_packet_time
                    .store(at_ms, Ordering::Relaxed);
                self.metrics.track_last_voice_packet(
                    &self.guild_metrics,
                    &self.channel_metrics,
                    at_ms,
                );
                self.metrics
                    .track_audio_packet_received(&self.guild_metrics, &self.channel_metrics);
            }
            let mut result = Ok(());
            for write in tick_writes(packet, silence_ticks) {
                result = match write {
                    TickWrite::Silence(mut frames) => {
                        // Bound each synchronous write to five seconds of audio,
                        // but drain the entire gap before the recovered packet.
                        let mut written = Ok(());
                        while frames > 0 {
                            let chunk = frames.min(250);
                            written = recording.writer.write_silence(chunk);
                            if written.is_err() {
                                break;
                            }
                            frames -= chunk;
                            if frames > 0 {
                                tokio::task::yield_now().await;
                            }
                        }
                        written
                    }
                    TickWrite::Packet(bytes, peak) => recording.writer.write_packet(bytes, peak),
                };
                if result.is_err() {
                    break;
                }
            }

            report_peaks_failure(&self.metrics, &mut recording.writer, &recording.file_name);
            if let Err(err) = result {
                error!("Writer error for ssrc {}: {}", ssrc, err);
                failed_ssrcs.push(ssrc);
            }
        }

        // A failed write has already advanced the writer's timeline past what
        // reached the file, so the writer cannot continue. Close it once instead
        // of failing again on every tick. As after a failed setup, the user's
        // next speaking update opens a fresh writer.
        for ssrc in failed_ssrcs {
            if let Some(recording) = self.recordings.remove_active_by_ssrc(ssrc) {
                self.finalize_recording(
                    ssrc,
                    recording,
                    VoiceEventType::WriterError,
                    timestamp(at_ms),
                )
                .await;
            }
        }
    }

    /// Keeps every file this actor writes live. Skipped while it writes none:
    /// creating a file refreshes the row in the same transaction.
    pub(super) async fn heartbeat_recorder(&self) {
        if self.recordings.tracked_audio_file_ids().is_empty() {
            return;
        }
        if let Err(err) = crate::database::recordings::heartbeat_recorder(
            &self.pool,
            &self.recorder_id,
            &self.recording_owner_instance_id,
            self.guild_id.to_i64(),
        )
        .await
        {
            warn!("recording heartbeat failed: {}", err);
            self.metrics.db_query_errors.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The actor is exiting with every recording finalized, so nothing it
    /// wrote should count as live any more.
    pub(super) async fn end_recorder(&self) {
        if let Err(err) =
            crate::database::recordings::end_recorder(&self.pool, &self.recorder_id).await
        {
            warn!("failed to end recorder heartbeat: {}", err);
            self.metrics.db_query_errors.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) async fn retry_unfinalized(&mut self) {
        for item in std::mem::take(&mut self.unfinalized) {
            match crate::database::recordings::finalize_recording(
                &self.pool,
                item.audio_file_id,
                &self.recording_owner_instance_id,
                item.duration_ms,
                item.finalize_reason_id,
            )
            .await
            {
                Ok(()) => info!(
                    file_name = item.file_name,
                    audio_file_id = item.audio_file_id,
                    "finalized recording row on retry"
                ),
                // Someone else closed the row (a reaper, or this instance
                // stopping); there is nothing left to finalize.
                Err(crate::database::DbError::UnexpectedRows { .. }) => warn!(
                    file_name = item.file_name,
                    audio_file_id = item.audio_file_id,
                    "recording row was already closed; dropping the retry"
                ),
                Err(err) => {
                    warn!(
                        file_name = item.file_name,
                        audio_file_id = item.audio_file_id,
                        "retrying recording finalize failed: {}",
                        err
                    );
                    self.metrics.db_query_errors.fetch_add(1, Ordering::Relaxed);
                    self.unfinalized.push(item);
                }
            }
        }
    }

    pub(super) async fn finalize_all_active_recordings(
        &mut self,
        event_type: VoiceEventType,
        close_time: chrono::DateTime<chrono::Utc>,
    ) {
        for (ssrc, recording) in self.recordings.take_all_active() {
            self.finalize_recording(ssrc, recording, event_type, close_time)
                .await;
        }
    }

    #[tracing::instrument(name = "voice.recording.finalize", skip_all, fields(
        writer_ok = tracing::field::Empty,
        row_ok = tracing::field::Empty,
    ))]
    pub(super) async fn finalize_recording(
        &mut self,
        ssrc: u32,
        mut recording: UserRecording,
        event_type: VoiceEventType,
        close_time: chrono::DateTime<chrono::Utc>,
    ) {
        let finalize_started = std::time::Instant::now();
        let mut finalize_reason = finalize_reason(event_type);
        let finished = recording.writer.finish();
        tracing::Span::current().record("writer_ok", finished.is_ok());
        report_peaks_failure(&self.metrics, &mut recording.writer, &recording.file_name);
        if let Err(err) = finished {
            error!("Failed to finalize writer for ssrc {}: {}", ssrc, err);
            finalize_reason = RecordingFinalizeReason::WriterError;
            self.metrics.track_recording_finalize_error();
            self.insert_receiver_voice_event(
                recording.user_id,
                ssrc,
                VoiceEventType::WriterError,
                &format!("finish: {}", err),
            )
            .await;
        }

        let time_elapsed = close_time
            .signed_duration_since(recording.start_time)
            .num_milliseconds();
        self.metrics.track_recording_finished(
            &self.guild_metrics,
            &self.channel_metrics,
            self.guild_id.get(),
            self.channel_id.get(),
            recording.user_id,
            time_elapsed as f64 / 1000.0,
        );
        let file_name = recording.file_name.clone();
        let audio_file_id = recording.audio_file_id;
        let user_id = recording.user_id;
        let rec_ssrc = recording.ssrc;

        let result = crate::database::recordings::finalize_recording(
            &self.pool,
            audio_file_id,
            &self.recording_owner_instance_id,
            time_elapsed,
            finalize_reason.id(),
        )
        .await;
        tracing::Span::current().record("row_ok", result.is_ok());
        if let Err(err) = result {
            error!(
                file_name,
                audio_file_id, "failed to finalize recording row: {}", err
            );
            self.metrics.db_query_errors.fetch_add(1, Ordering::Relaxed);
            if !matches!(err, crate::database::DbError::UnexpectedRows { .. }) {
                self.unfinalized.push(Unfinalized {
                    audio_file_id,
                    file_name: file_name.clone(),
                    duration_ms: time_elapsed,
                    finalize_reason_id: finalize_reason.id(),
                });
            }
        }
        self.metrics
            .track_recording_finalize_duration(finalize_started.elapsed().as_secs_f64());

        self.insert_receiver_voice_event(user_id, rec_ssrc, event_type, "Writer closed")
            .await;
    }

    async fn create_recording(
        &self,
        now: chrono::DateTime<chrono::Utc>,
        user_id: u64,
    ) -> crate::database::DbResult<crate::database::recordings::RecordingHandle> {
        // Snapshot the participant's connection, never the bot's. A different
        // visit to the same channel must not reopen a previous recording.
        let voice_session_hash = self.env.cache.guild(self.guild_id).and_then(|guild| {
            let state = guild.voice_states.get(&UserId::new(user_id))?;
            if state.channel_id != Some(self.channel_id) || state.session_id.is_empty() {
                return None;
            }
            Some(
                Sha256::new()
                    .chain_update(self.guild_id.get().to_be_bytes())
                    .chain_update(user_id.to_be_bytes())
                    .chain_update(state.session_id.as_bytes())
                    .finalize()
                    .into(),
            )
        });
        match crate::database::recordings::create_recording(
            &self.pool,
            self.guild_id.to_i64(),
            self.channel_id.to_i64(),
            user_id.to_i64(),
            now,
            crate::database::recordings::RecordingOwner {
                instance_id: &self.recording_owner_instance_id,
                recorder_id: &self.recorder_id,
                voice_session_hash,
            },
        )
        .await
        {
            Ok(handle) => Ok(handle),
            Err(
                err @ (crate::database::DbError::RecordingExcluded
                | crate::database::DbError::RecordingOptedOut),
            ) => Err(err),
            Err(err) => {
                error!("failed to create recording db/path handle: {}", err);
                self.metrics
                    .db_insert_failures
                    .fetch_add(1, Ordering::Relaxed);
                self.metrics.db_query_errors.fetch_add(1, Ordering::Relaxed);
                Err(err)
            }
        }
    }

    async fn insert_receiver_voice_event(
        &self,
        user_id: u64,
        ssrc: u32,
        event_type: VoiceEventType,
        details: &str,
    ) {
        if let Err(err) = crate::database::voice_events::insert_receiver_voice_event(
            &self.pool,
            self.guild_id.to_i64(),
            user_id.to_i64(),
            ssrc.to_i64(),
            event_type as i32,
            details,
        )
        .await
        {
            warn!(
                guild_id = self.guild_id.get(),
                user_id,
                ssrc,
                event_type_id = event_type as i32,
                "failed to insert receiver voice event: {}",
                err
            );
            self.metrics
                .db_insert_failures
                .fetch_add(1, Ordering::Relaxed);
            self.metrics.db_query_errors.fetch_add(1, Ordering::Relaxed);
        }
    }

    async fn mark_recording_setup_failed(
        &self,
        audio_file_id: i64,
        reason: RecordingFinalizeReason,
    ) {
        if let Err(err) = crate::database::recordings::mark_recording_setup_failed(
            &self.pool,
            audio_file_id,
            &self.recording_owner_instance_id,
            reason.id(),
        )
        .await
        {
            warn!(
                audio_file_id,
                reason = reason.as_str(),
                "failed to mark recording setup failure: {}",
                err
            );
            self.metrics.db_query_errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn finalize_reason(event_type: VoiceEventType) -> RecordingFinalizeReason {
    match event_type {
        VoiceEventType::WriterOpen => RecordingFinalizeReason::Unknown,
        VoiceEventType::WriterClose => RecordingFinalizeReason::WriterClose,
        VoiceEventType::WriterError => RecordingFinalizeReason::WriterError,
        VoiceEventType::ZombieReaped => RecordingFinalizeReason::ZombieReaped,
    }
}

/// Logs and counts a recording that lost its peaks file. Its audio is
/// unaffected, and the web server decodes it for a waveform once it ends.
fn report_peaks_failure(
    metrics: &crate::BotMetrics,
    writer: &mut RecordingWriter<BufWriter<File>>,
    file_name: &str,
) {
    if let Some(error) = writer.take_peaks_failure() {
        warn!(
            file_name,
            "recording continues without waveform peaks: {error}"
        );
        metrics.track_waveform_peaks_failure();
    }
}

/// One ordered write for a tick.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TickWrite<'a> {
    Silence(u64),
    /// An Opus packet and the peak of its decoded audio.
    Packet(&'a [u8], FramePeak),
}

/// The writes for one tick, in timeline order. A dropped tick occupied the
/// frames BEFORE the delivered packet, so the compensating silence comes first;
/// writing it afterwards would place the recovered packet early and every
/// later frame would keep that offset.
pub(super) fn tick_writes<'a>(
    packet: Option<&'a VoicePacket>,
    silence_ticks: u32,
) -> Vec<TickWrite<'a>> {
    match packet {
        Some(packet) => {
            let mut writes = Vec::with_capacity(2);
            if silence_ticks > 0 {
                writes.push(TickWrite::Silence(u64::from(silence_ticks)));
            }
            writes.push(TickWrite::Packet(&packet.opus, packet.peak));
            writes
        }
        None => vec![TickWrite::Silence(1 + u64::from(silence_ticks))],
    }
}

#[cfg(test)]
mod tests {
    use super::{TickWrite, VoicePacket, tick_writes};
    use sakiot_peaks::FramePeak;

    #[test]
    fn compensation_silence_precedes_the_recovered_packet() {
        let peak = FramePeak { min: -4, max: 5 };
        let packet = VoicePacket {
            ssrc: 1,
            opus: vec![1, 2, 3],
            peak,
        };
        assert_eq!(
            tick_writes(Some(&packet), 3),
            vec![TickWrite::Silence(3), TickWrite::Packet(&[1, 2, 3], peak)],
        );
        // Without dropped ticks the packet is written on its own.
        assert_eq!(
            tick_writes(Some(&packet), 0),
            vec![TickWrite::Packet(&[1, 2, 3], peak)],
        );
    }

    #[test]
    fn a_silent_user_writes_one_frame_per_tick_plus_the_debt() {
        assert_eq!(tick_writes(None, 0), vec![TickWrite::Silence(1)]);
        assert_eq!(tick_writes(None, 4), vec![TickWrite::Silence(5)]);
    }
}
