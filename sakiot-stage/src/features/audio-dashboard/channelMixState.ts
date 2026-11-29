import type {
	ChannelMixParticipantSettings,
	ChannelMixResponse,
	ChannelMixSourceSegment,
} from "../../app/apiSlice";
import { LIVE_CATCH_UP_SLACK_SECONDS } from "./logicalSessionPlaybackState";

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
 * Whether a live source's playlist is still far behind the end the server
 * reported for it: the server builds a live playlist from the start of the
 * recording when a listener first asks, much faster than real time.
 */
export function liveSourceCatchingUp(
	segment: LiveSourceExtent,
	reachSeconds: number,
): boolean {
	return (
		reachOnMixMs(segment, reachSeconds) <
		segment.end_ms - LIVE_CATCH_UP_SLACK_SECONDS * 1_000
	);
}

/**
 * Where a live source's audio ends now, on the mix timeline. A playlist not
 * loaded yet, or one the server is still building, says nothing about that:
 * the edge is then `LIVE_CATCH_UP_SLACK_SECONDS` before the end the server
 * reported, which a caught-up playlist always reaches.
 */
export function liveSourceEdgeMs(
	segment: LiveSourceExtent,
	reachSeconds: number | null,
): number {
	const behindReported = Math.max(
		segment.start_ms,
		segment.end_ms - LIVE_CATCH_UP_SLACK_SECONDS * 1_000,
	);
	return reachSeconds === null
		? behindReported
		: Math.max(behindReported, reachOnMixMs(segment, reachSeconds));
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
