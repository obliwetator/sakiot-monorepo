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
 * Where a live fragment's media starts for `wantedSeconds`: there, or
 * `LIVE_EDGE_MARGIN_SECONDS` behind the end of its playlist if that comes
 * first, rather than stall at the very end. `reachSeconds` is that end,
 * `null` while the player does not know it yet. The playlist covers what has
 * been recorded up to a few seconds ago.
 */
export function liveStartSeconds(
	wantedSeconds: number,
	reachSeconds: number | null,
): number {
	if (reachSeconds === null) return wantedSeconds;
	return Math.min(
		wantedSeconds,
		Math.max(0, reachSeconds - LIVE_EDGE_MARGIN_SECONDS),
	);
}
