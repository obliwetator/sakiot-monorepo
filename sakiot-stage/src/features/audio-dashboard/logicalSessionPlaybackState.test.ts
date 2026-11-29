import { describe, expect, test } from "bun:test";
import {
	clampPlaybackPosition,
	isSameMediaSegment,
	isSameTimelineSegment,
	liveStartSeconds,
	parseSessionDeepLink,
	segmentAtPosition,
	selectionForTab,
	shouldRetryMediaLoad,
} from "./logicalSessionPlaybackState";
import type { PlaybackSegment } from "./logicalSessionTimeline";
import { parseSilenceRemovalStatus } from "./silenceRemovalState";

// `audio_file_id` is a Discord snowflake: the API contract (and the server)
// types it as a string, so the fixture must too.
const audio = (
	id: string,
	start_ms: number,
	end_ms: number,
): PlaybackSegment => ({
	kind: "audio",
	start_ms,
	end_ms,
	media_url: `/audio/${id}`,
	audio_file_id: id,
});

describe("session deep links", () => {
	test("parses stamp and silence-free timeline flags", () => {
		expect(
			parseSessionDeepLink("?t=12.5&clip=stamp&timeline=silence-free"),
		).toEqual({ positionMs: 12_500, fromStamp: true, silenceFree: true });
	});

	test("rejects missing, negative, and nonnumeric positions", () => {
		expect(parseSessionDeepLink("?clip=stamp")).toBeNull();
		expect(parseSessionDeepLink("?t=-1")).toBeNull();
		expect(parseSessionDeepLink("?t=nope")).toBeNull();
	});
});

describe("playback state helpers", () => {
	test("selects segments with end-exclusive bounds", () => {
		const segments = [audio("1", 0, 1_000), audio("2", 1_000, 2_000)];
		expect(segmentAtPosition(segments, 999)?.audio_file_id).toBe("1");
		expect(segmentAtPosition(segments, 1_000)?.audio_file_id).toBe("2");
		expect(segmentAtPosition(segments, 2_000)).toBeUndefined();
	});

	test("clamps seeks to session bounds", () => {
		expect(clampPlaybackPosition(-5, 100)).toBe(0);
		expect(clampPlaybackPosition(50, 100)).toBe(50);
		expect(clampPlaybackPosition(500, 100)).toBe(100);
	});

	test("recognizes same physical media across state refresh", () => {
		expect(isSameMediaSegment(audio("1", 0, 1_000), audio("1", 0, 2_000))).toBe(
			true,
		);
		expect(isSameMediaSegment(audio("1", 0, 1_000), audio("2", 0, 1_000))).toBe(
			false,
		);
	});

	test("follows a growing segment across manifest revisions", () => {
		const live: PlaybackSegment = {
			...audio("1", 0, 1_000),
			kind: "active_hls",
		};
		expect(isSameTimelineSegment(live, audio("1", 0, 4_000))).toBe(true);
		expect(isSameTimelineSegment(live, audio("2", 0, 4_000))).toBe(false);
		const silence = (start_ms: number, end_ms: number): PlaybackSegment => ({
			kind: "silence",
			start_ms,
			end_ms,
		});
		expect(isSameTimelineSegment(silence(5, 10), silence(5, 30))).toBe(true);
		expect(isSameTimelineSegment(silence(5, 10), silence(6, 30))).toBe(false);
	});

	test("allows exactly one auth retry until successful load resets it", () => {
		expect(shouldRetryMediaLoad(false, true)).toBe(true);
		expect(shouldRetryMediaLoad(true, true)).toBe(false);
		expect(shouldRetryMediaLoad(false, false)).toBe(false);
	});

	test("reconciles tab selection without sharing mutable tuples", () => {
		const normal: [number, number] = [1_000, 2_000];
		expect(selectionForTab("normal", normal, null, 5_000)).toBe(normal);
		expect(selectionForTab("silence", normal, null, 5_000)).toEqual([0, 5_000]);
		const silence: [number, number] = [500, 1_500];
		expect(selectionForTab("silence", normal, silence, 5_000)).toBe(silence);
	});
});

describe("silence-removal status parsing", () => {
	test("clamps finite progress and preserves known states", () => {
		expect(
			parseSilenceRemovalStatus({ status: "processing", progress: 120.2 }),
		).toEqual({ status: "processing", progress: 100 });
		expect(
			parseSilenceRemovalStatus({ status: "ready", progress: 99.6 }),
		).toEqual({ status: "ready", progress: 100 });
	});

	test("normalizes malformed server values", () => {
		expect(parseSilenceRemovalStatus(null)).toEqual({
			status: "failed",
			progress: 0,
		});
		expect(
			parseSilenceRemovalStatus({ status: "unknown", progress: Number.NaN }),
		).toEqual({ status: "idle", progress: 0 });
	});
});

describe("where a live fragment starts", () => {
	// A four-hour fragment whose playlist the server rebuilt from its start.
	const building = {
		reachSeconds: 1_000,
		recordedSeconds: 14_400,
		grownSeconds: 0,
		waitedSeconds: 0,
	};

	test("a position the playlist covers plays as asked", () => {
		expect(liveStartSeconds(500, building)).toBe(500);
	});

	test("a position past a playlist that is still catching up waits", () => {
		expect(liveStartSeconds(10_000, building)).toBeNull();
		expect(
			liveStartSeconds(10_000, {
				...building,
				reachSeconds: 9_000,
				grownSeconds: 8_000,
				waitedSeconds: 20,
			}),
		).toBeNull();
	});

	test("past a caught-up playlist, playback starts behind its live edge", () => {
		expect(
			liveStartSeconds(14_399, { ...building, reachSeconds: 14_396 }),
		).toBe(14_394);
	});

	test("a playlist that stops outpacing real time is as far as it goes", () => {
		// Still inside the grace period: keep waiting.
		expect(liveStartSeconds(10_000, { ...building, waitedSeconds: 5 })).toBe(
			null,
		);
		// Stalled.
		expect(liveStartSeconds(10_000, { ...building, waitedSeconds: 6 })).toBe(
			998,
		);
		// Growing only as fast as the recording.
		expect(
			liveStartSeconds(10_000, {
				...building,
				reachSeconds: 1_006,
				grownSeconds: 6,
				waitedSeconds: 6,
			}),
		).toBe(1_004);
	});
});
