//! Reconnect a participant's interrupted recording on the first new writer.
//! All mutations share the fragment transaction, its policy and ownership
//! checks, and its guild/user locks. A retry cannot publish a second gap.
use std::io::{BufReader, SeekFrom};

use super::*;

// Allow a cold boot, a 120 s lease timeout and bot warm-up. A much later
// return is a separate recording even if Discord kept the connection open.
const MAX_GAP_MS: i64 = 5 * 60 * 1_000;

/// A stopped writer may have lost its buffered tail. Use the last complete
/// CRC-checked Ogg page, not the cleanup timestamp or a zero-duration reaper
/// sentinel. Two maximum-sized pages cover a partial page and its predecessor.
fn stored_duration_ms(path: &Path) -> Option<i64> {
    let file = std::fs::File::open(path).ok()?;
    let offset = file.metadata().ok()?.len().saturating_sub(2 * 65_307);
    let mut reader = ogg::reading::PacketReader::new(BufReader::new(file));
    reader.seek_bytes(SeekFrom::Start(offset)).ok()?;
    let mut last = None;
    while let Ok(Some(packet)) = reader.read_packet() {
        let samples = packet.absgp_page();
        if samples > 0 && samples.is_multiple_of(960) {
            last = i64::try_from(samples / 48).ok();
        }
    }
    last
}

pub(super) async fn recover_interruption(
    tx: &mut Transaction<'_, Postgres>,
    guild_id: i64,
    channel_id: i64,
    user_id: i64,
    now_ms: i64,
    owner: RecordingOwner<'_>,
    root: &Path,
) -> DbResult<()> {
    // Choose the latest visit BEFORE checking the hash. Never reach back
    // past a newer session or an ordinary pending handoff. A new lease can
    // arrive before the periodic stale-session sweep has run. Only include
    // the same actor for a retry of a still-open restart fragment.
    let Some(row) = sqlx::query!(
        r#"SELECT rs.id, rs.state, rs.current_channel_id, af.id AS file_id, af.start_ts, af.end_ts,
                  af.channel_id, af.year, af.month, af.file_name,
                  af.voice_session_hash,
                  EXISTS (SELECT FROM live_audio_files WHERE id=af.id) AS "live!"
             FROM recording_sessions rs
             JOIN audio_files af ON af.recording_session_id=rs.id
                                AND af.segment_index=rs.last_segment_index
            WHERE rs.id = (SELECT id FROM recording_sessions
                            WHERE guild_id=$1 AND user_id=$2
                            ORDER BY started_at DESC, id DESC LIMIT 1)
              AND rs.deletion_requested_at IS NULL AND rs.next_fragment_start_at IS NULL
              AND af.guild_id=$1 AND af.user_id=$2
              AND ((rs.state='finalized' AND rs.end_reason IN ('instance_stopped','owner_lost')
                    AND af.voice_session_hash IS NOT NULL)
                OR (rs.state='active' AND af.recorder_id IS DISTINCT FROM $3
                    AND (af.end_ts IS NULL OR af.reaped OR rs.owner_instance_id IS DISTINCT FROM $4))
                OR (rs.state='active' AND af.end_ts IS NULL AND EXISTS (
                    SELECT FROM recording_gaps g WHERE g.recording_session_id=rs.id
                      AND g.reason='restart' AND g.ended_at=to_timestamp(af.start_ts::double precision / 1000))))
              AND (af.finalize_reason_id IS NULL OR af.finalize_reason_id IN (1,3))
            FOR UPDATE OF rs, af"#,
        guild_id,
        user_id,
        owner.recorder_id,
        owner.instance_id
    )
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(());
    };

    if row.live {
        return Err(DbError::UnexpectedRows {
            operation: "recover interrupted recording with a live writer",
            expected: 0,
            actual: 1,
        });
    }

    let same_visit = owner.voice_session_hash.as_ref().is_some_and(|hash| {
        row.current_channel_id == Some(channel_id)
            && row.channel_id == channel_id
            && row.voice_session_hash.as_deref() == Some(hash.as_slice())
    });
    let start_ms = row.start_ts.unwrap_or(0);
    let measured_end = if same_visit && start_ms > 0 {
        let key = RecordingKey::new(
            guild_id,
            channel_id,
            row.year,
            row.month as u32,
            row.file_name,
        );
        let path = root
            .join(key.dir_suffix())
            .join(format!("{}.ogg", key.stem));
        tokio::task::spawn_blocking(move || stored_duration_ms(&path))
            .await
            .ok()
            .flatten()
            .and_then(|duration| start_ms.checked_add(duration))
    } else {
        None
    };
    let recoverable_end =
        measured_end.filter(|end| (1..=MAX_GAP_MS).contains(&now_ms.saturating_sub(*end)));
    let end_ms = recoverable_end.or(row.end_ts).unwrap_or(start_ms);
    // A clean close can differ from the audio duration by a few ticks.
    // Preserve its close reason while aligning the manifest with the media.
    if row.end_ts != Some(end_ms) {
        sqlx::query!(
            "UPDATE audio_files SET end_ts=$2, reaped=reaped OR end_ts IS NULL,
                finalize_reason_id=CASE WHEN end_ts IS NULL THEN 3 ELSE finalize_reason_id END
              WHERE id=$1",
            row.file_id,
            end_ms
        )
        .execute(&mut **tx)
        .await?;
    }
    if recoverable_end.is_none() {
        if row.state == "active" {
            sqlx::query!(
                "UPDATE recording_sessions SET state='finalized', owner_instance_id=NULL,
                    ended_at=to_timestamp($2::double precision / 1000), end_reason='owner_lost',
                    updated_at=now() WHERE id=$1",
                row.id,
                end_ms as f64
            )
            .execute(&mut **tx)
            .await?;
        }
        return Ok(());
    }

    sqlx::query!(
        "UPDATE recording_sessions SET state='active', ended_at=NULL, end_reason=NULL,
            owner_instance_id=$2, next_fragment_start_at=NULL, updated_at=now() WHERE id=$1",
        row.id,
        owner.instance_id
    )
    .execute(&mut **tx)
    .await?;
    sqlx::query!(
        "INSERT INTO recording_gaps
            (recording_session_id, started_at, ended_at, reason, from_channel_id, to_channel_id)
         VALUES ($1, to_timestamp($2::double precision / 1000),
                 to_timestamp($3::double precision / 1000), 'restart', $4, $4)",
        row.id,
        end_ms as f64,
        now_ms as f64,
        channel_id
    )
    .execute(&mut **tx)
    .await?;
    insert_session_event_in_tx(
        tx,
        row.id,
        end_ms,
        "recording_restart",
        Some(channel_id),
        None,
        serde_json::json!({
            "started_at_ms": end_ms,
            "resumed_at_ms": now_ms,
            "duration_ms": now_ms - end_ms,
        }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::stored_duration_ms;
    use crate::events::ogg_opus_writer::OggOpusWriter;

    #[test]
    fn long_tracks_can_be_measured_from_the_tail_and_broken_headers_are_rejected()
    -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("tail.ogg");
        std::fs::write(&path, b"OggS")?;
        assert_eq!(stored_duration_ms(&path), None);
        let mut bytes = Vec::new();
        {
            let mut writer = OggOpusWriter::new(&mut bytes, 1, 0)?;
            for _ in 0..2_000 {
                writer.write_packet(&[0x55; 120])?;
            }
            writer.finish()?;
        }
        assert!(bytes.len() > 2 * 65_307);
        std::fs::write(&path, bytes)?;
        assert_eq!(stored_duration_ms(&path), Some(40_000));
        Ok(())
    }
}
