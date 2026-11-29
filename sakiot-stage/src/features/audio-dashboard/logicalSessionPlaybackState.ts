import { LIVE_EDGE_MARGIN_SECONDS } from "../../shared/attachHls";
import type { SessionSelection } from "./logicalSessionSelection";
import type { PlaybackSegment } from "./logicalSessionTimeline";

export interface SessionDeepLink {
	positionMs: number;
	fromStamp: boolean;
	silenceFree: boolean;
}

export function parseSessionDeepLink(search: string): SessionDeepLink | null {
	const params = new URLSearchParams(search);
	const rawPosition = params.get("t");
	if (rawPosition === null) return null;
	const seconds = Number(rawPosition);
	if (!Number.isFinite(seconds) || seconds < 0) return null;
	return {
		positionMs: seconds * 1_000,
		fromStamp: params.get("clip") === "stamp",
		silenceFree: params.get("timeline") === "silence-free",
	};
}

export function segmentAtPosition(
	segments: readonly PlaybackSegment[],
	positionMs: number,
): PlaybackSegment | undefined {
	return segments.find(
		(segment) => positionMs >= segment.start_ms && positionMs < segment.end_ms,
	);
}

export function clampPlaybackPosition(
	positionMs: number,
	durationMs: number,
): number {
	return Math.max(0, Math.min(positionMs, durationMs));
}

export function shouldRetryMediaLoad(
	retryAttempted: boolean,
	generationMatches: boolean,
): boolean {
	return generationMatches && !retryAttempted;
}

export function selectionForTab(
	tab: "normal" | "silence",
	normal: SessionSelection,
	silence: SessionSelection | null,
	silenceDurationMs: number,
): SessionSelection {
	if (tab === "normal") return normal;
	return silence ?? [0, Math.max(0, silenceDurationMs)];
}

export function isSameMediaSegment(
	left: PlaybackSegment | null,
	right: PlaybackSegment | undefined,
): boolean {
	if (!left || !right || left.kind === "silence" || right.kind === "silence") {
		return false;
	}
	if (left.kind !== right.kind || left.start_ms !== right.start_ms)
		return false;
	if (left.audio_file_id && right.audio_file_id) {
		return left.audio_file_id === right.audio_file_id;
	}
	return Boolean(left.media_url && left.media_url === right.media_url);
}

/**
 * The same stretch of timeline across manifest revisions, whose end may have
 * moved: a fragment by its audio file (its kind changes from `active_hls` to
 * a file when the recording finalizes it), silence by where it starts.
 */
export function isSameTimelineSegment(
	left: PlaybackSegment,
	right: PlaybackSegment,
): boolean {
	if (left.audio_file_id && right.audio_file_id) {
		return left.audio_file_id === right.audio_file_id;
	}
	return (
		left.kind === "silence" &&
		right.kind === "silence" &&
		left.start_ms === right.start_ms
	);
}

/**
 * How far a live fragment's playlist may trail what the manifest says the
 * fragment has recorded and still be at its live edge. ffmpeg lists a 2 s
 * segment once it is complete, the player re-reads the playlist every 2 s,
 * and the bot writes ~500 ms pages, so the edge trails by up to about 5 s.
 */
export const LIVE_CATCH_UP_SLACK_SECONDS = 10;

/**
 * How long a wait gives a live playlist to show it is catching up: three
 * re-reads at its 2 s target duration.
 */
export const LIVE_CATCH_UP_GRACE_SECONDS = 6;

export interface LivePlaylistReach {
	/** How far the fragment's media reaches now, in fragment seconds. */
	reachSeconds: number;
	/** How much the latest manifest says the fragment has recorded. */
	recordedSeconds: number;
	/** How far the reach has moved since the wait began. */
	grownSeconds: number;
	/** Wall-clock seconds since the wait began. */
	waitedSeconds: number;
}

/**
 * Where a live fragment's media starts for `wantedSeconds`, or `null` to wait
 * for its playlist.
 *
 * The server builds a live playlist from the start of the recording when a
 * listener first asks for it, and again after a minute without one. It
 * remuxes hundreds of times faster than real time, but until it catches up
 * the playlist ends far behind what has been recorded, and the element clamps
 * a seek past that end. A position the playlist has not reached yet waits
 * for it.
 *
 * A caught-up playlist's end is the live edge: playback starts
 * `LIVE_EDGE_MARGIN_SECONDS` behind it. So it does once a playlist stops
 * outpacing real time, as one whose recording stalls does, rather than wait
 * for audio that will not come.
 */
export function liveStartSeconds(
	wantedSeconds: number,
	reach: LivePlaylistReach,
): number | null {
	const edge = Math.max(0, reach.reachSeconds - LIVE_EDGE_MARGIN_SECONDS);
	if (wantedSeconds <= edge) return wantedSeconds;
	const caughtUp =
		reach.reachSeconds >= reach.recordedSeconds - LIVE_CATCH_UP_SLACK_SECONDS;
	const catchingUp =
		reach.waitedSeconds < LIVE_CATCH_UP_GRACE_SECONDS ||
		reach.grownSeconds >= 2 * reach.waitedSeconds;
	return caughtUp || !catchingUp ? edge : null;
}
