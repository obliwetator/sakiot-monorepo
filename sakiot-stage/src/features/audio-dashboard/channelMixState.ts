import type {
	ChannelMixParticipantSettings,
	ChannelMixResponse,
	ChannelMixSourceSegment,
} from "../../app/apiSlice";

/**
 * How far a live source's playlist may end behind the end the server reports
 * for it. The server lists a 2 s segment once it is complete and the
 * recorder writes 500 ms pages, so a playlist ends up to 2.5 s behind the
 * recording, and the player re-reads it every 2 s.
 */
const LIVE_LATENCY_SECONDS = 5;

const CHANNEL_MIX_STATUSES = [
	"unavailable",
	"waiting",
	"idle",
	"processing",
	"ready",
	"failed",
] as const satisfies readonly ChannelMixResponse["status"][];

export function parseChannelMixStatus(
	value: unknown,
): ChannelMixResponse["status"] | null {
	return typeof value === "string" &&
		CHANNEL_MIX_STATUSES.includes(value as ChannelMixResponse["status"])
		? (value as ChannelMixResponse["status"])
		: null;
}

export function channelMixPollInterval(status: unknown): number {
	const parsed = parseChannelMixStatus(status);
	if (parsed === "processing") return 1_500;
	return 0;
}

export function canGenerateChannelMix(
	status: unknown,
	finalized: boolean,
	serverCanGenerate = finalized,
	settings: readonly ChannelMixParticipantSettings[] = [],
	renderDirty = false,
): boolean {
	const parsed = parseChannelMixStatus(status);
	return (
		finalized &&
		serverCanGenerate &&
		(parsed === "idle" ||
			parsed === "failed" ||
			(parsed === "ready" && renderDirty)) &&
		(settings.length === 0 ||
			settings.some((participant) => !participant.muted))
	);
}

export const CHANNEL_MIX_MIN_GAIN_DB = -60;
export const CHANNEL_MIX_MAX_GAIN_DB = 12;

export function clampChannelMixGain(gainDb: number): number {
	if (!Number.isFinite(gainDb)) return 0;
	return Math.min(
		CHANNEL_MIX_MAX_GAIN_DB,
		Math.max(CHANNEL_MIX_MIN_GAIN_DB, gainDb),
	);
}

export function commonLiveSeekPosition(
	edgesMs: readonly number[],
	behindEdgeMs = 2_000,
): number | null {
	const finiteEdges = edgesMs.filter((edge) => Number.isFinite(edge));
	if (finiteEdges.length === 0) return null;
	return Math.max(0, Math.min(...finiteEdges) - behindEdgeMs);
}

type LiveSourceExtent = Pick<
	ChannelMixSourceSegment,
	"start_ms" | "end_ms" | "source_offset_ms"
>;

/** Where `reachSeconds` of a source's media falls on the mix timeline. */
function reachOnMixMs(segment: LiveSourceExtent, reachSeconds: number): number {
	return segment.start_ms + reachSeconds * 1_000 - segment.source_offset_ms;
}

/**
 * Where a live source's audio ends now, on the mix timeline: where its
 * playlist ends (`reachSeconds`), or, before the playlist is loaded,
 * `LIVE_LATENCY_SECONDS` before the end the server reported.
 */
export function liveSourceEdgeMs(
	segment: LiveSourceExtent,
	reachSeconds: number | null,
): number {
	if (reachSeconds !== null) return reachOnMixMs(segment, reachSeconds);
	return Math.max(
		segment.start_ms,
		segment.end_ms - LIVE_LATENCY_SECONDS * 1_000,
	);
}

/**
 * Whether a channel-mix source element must be repositioned before (re)starting.
 *
 * A paused element always needs the target position. A playing element is only
 * repositioned once it has drifted past the tolerance: writing `currentTime`
 * on a playing element re-fires `canplay`, so seeking unconditionally from a
 * `canplay` handler loops forever.
 */
export function shouldSeekSource(
	currentSeconds: number,
	targetSeconds: number,
	paused: boolean,
	toleranceMs = 150,
): boolean {
	if (paused) return true;
	if (!Number.isFinite(currentSeconds) || !Number.isFinite(targetSeconds)) {
		return false;
	}
	return Math.abs(currentSeconds - targetSeconds) * 1_000 > toleranceMs;
}
