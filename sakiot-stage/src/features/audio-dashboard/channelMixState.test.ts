import { describe, expect, test } from "bun:test";
import {
	canGenerateChannelMix,
	channelMixPollInterval,
	clampChannelMixGain,
	commonLiveSeekPosition,
	liveSourceCatchingUp,
	liveSourceEdgeMs,
	parseChannelMixStatus,
	shouldSeekSource,
} from "./channelMixState";

describe("channel mix status parsing", () => {
	test("accepts every server status", () => {
		expect(parseChannelMixStatus("unavailable")).toBe("unavailable");
		expect(parseChannelMixStatus("waiting")).toBe("waiting");
		expect(parseChannelMixStatus("idle")).toBe("idle");
		expect(parseChannelMixStatus("processing")).toBe("processing");
		expect(parseChannelMixStatus("ready")).toBe("ready");
		expect(parseChannelMixStatus("failed")).toBe("failed");
	});

	test("rejects malformed status values", () => {
		expect(parseChannelMixStatus("complete")).toBeNull();
		expect(parseChannelMixStatus(null)).toBeNull();
		expect(parseChannelMixStatus(1)).toBeNull();
	});

	test("polls only while a mix is rendering", () => {
		expect(channelMixPollInterval("waiting")).toBe(0);
		expect(channelMixPollInterval("processing")).toBe(1_500);
		expect(channelMixPollInterval("ready")).toBe(0);
		expect(channelMixPollInterval(undefined)).toBe(0);
	});

	test("only finalized idle or failed mixes can be generated", () => {
		expect(canGenerateChannelMix("idle", true)).toBe(true);
		expect(canGenerateChannelMix("failed", true)).toBe(true);
		expect(canGenerateChannelMix("waiting", true)).toBe(false);
		expect(canGenerateChannelMix("idle", false)).toBe(false);
	});

	test("mute rules control generation", () => {
		expect(
			canGenerateChannelMix("idle", true, true, [
				{ user_id: "1", gain_db: 0, muted: true },
				{ user_id: "2", gain_db: 0, muted: true },
			]),
		).toBe(false);
		expect(clampChannelMixGain(-100)).toBe(-60);
		expect(clampChannelMixGain(100)).toBe(12);
		expect(commonLiveSeekPosition([10_000, 12_000])).toBe(8_000);
		expect(commonLiveSeekPosition([])).toBeNull();
	});
});

describe("channel mix source seeking", () => {
	test("a paused source always seeks to the target", () => {
		expect(shouldSeekSource(0, 100, true)).toBe(true);
		expect(shouldSeekSource(100, 100, true)).toBe(true);
	});

	test("a playing source within tolerance is left alone", () => {
		// Seeking a playing element re-fires canplay; an unconditional seek
		// from the canplay handler feeds itself.
		expect(shouldSeekSource(10, 10, false)).toBe(false);
		expect(shouldSeekSource(10, 10.1, false)).toBe(false);
		expect(shouldSeekSource(10, 9.86, false)).toBe(false);
	});

	test("a playing source seeks only after drifting past the tolerance", () => {
		expect(shouldSeekSource(10, 10.2, false)).toBe(true);
		expect(shouldSeekSource(10, 9.8, false)).toBe(true);
		expect(shouldSeekSource(10, 10.5, false, 1_000)).toBe(false);
	});

	test("non-finite positions never trigger a seek while playing", () => {
		expect(shouldSeekSource(Number.NaN, 10, false)).toBe(false);
		expect(shouldSeekSource(10, Number.NaN, false)).toBe(false);
	});
});

describe("live channel mix sources", () => {
	// A source two minutes into its recording when the mix starts, recorded
	// up to "now" at 4 h on the mix timeline.
	const source = {
		start_ms: 60_000,
		end_ms: 14_400_000,
		source_offset_ms: 120_000,
	};
	const reachAt = (mixMs: number) =>
		(mixMs - source.start_ms + source.source_offset_ms) / 1_000;

	test("a playlist far behind the reported end is catching up", () => {
		expect(liveSourceCatchingUp(source, reachAt(1_000_000))).toBe(true);
		expect(liveSourceCatchingUp(source, reachAt(14_395_000))).toBe(false);
	});

	test("the live edge is where a caught-up playlist ends", () => {
		expect(liveSourceEdgeMs(source, reachAt(14_396_000))).toBe(14_396_000);
	});

	test("without a caught-up playlist the edge stays behind the reported end", () => {
		expect(liveSourceEdgeMs(source, reachAt(1_000_000))).toBe(14_390_000);
		expect(liveSourceEdgeMs(source, null)).toBe(14_390_000);
		// Never before the source starts.
		expect(liveSourceEdgeMs({ ...source, end_ms: 65_000 }, null)).toBe(60_000);
	});
});
