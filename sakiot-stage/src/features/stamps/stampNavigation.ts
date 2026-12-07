export interface StampPlaybackData {
	stamp_ts: number;
	offset_ms: number;
	recording_session_id?: string | null;
	session_started_at_ms?: number | null;
}

export interface StampPlaybackTarget {
	path: string;
	relativeSeconds: number;
}

/** Where a stamp plays: its session, at the stamp's time within it. */
export function buildStampPlaybackTarget(
	stamp: StampPlaybackData,
	guildId: string,
): StampPlaybackTarget | null {
	const sessionId = stamp.recording_session_id?.trim();
	if (
		!sessionId ||
		stamp.session_started_at_ms == null ||
		!Number.isFinite(stamp.session_started_at_ms)
	) {
		return null;
	}
	const relativeSeconds = Math.max(
		0,
		(stamp.stamp_ts - stamp.session_started_at_ms + stamp.offset_ms) / 1_000,
	);
	return {
		path: `/dashboard/${encodeURIComponent(guildId)}/audio/session/${encodeURIComponent(sessionId)}?t=${relativeSeconds}&clip=stamp`,
		relativeSeconds,
	};
}
