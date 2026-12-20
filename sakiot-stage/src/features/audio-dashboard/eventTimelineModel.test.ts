import { describe, expect, it } from "bun:test";
import {
	type AudioTimelineEvent,
	buildEventTimelineModel,
	clusterTimelinePoints,
	formatTimelineOffset,
} from "./eventTimelineModel";

function event(
	event_type: string,
	offset_ms: number,
	extra: Partial<AudioTimelineEvent> = {},
): AudioTimelineEvent {
	return { event_type, offset_ms, ...extra };
}

describe("buildEventTimelineModel", () => {
	it("pairs toggle events into state intervals regardless of event casing", () => {
		const model = buildEventTimelineModel(
			[event("SELF_MUTE", 60_000), event("self_unmute", 180_000)],
			240_000,
		);

		expect(model.totalEvents).toBe(2);
		expect(model.lanes).toHaveLength(1);
		expect(model.lanes[0]?.id).toBe("mute");
		expect(model.lanes[0]?.points).toEqual([]);
		expect(model.lanes[0]?.intervals).toMatchObject([
			{
				startMs: 60_000,
				endMs: 180_000,
				label: "Muted",
				track: 1,
				startsAtBoundary: false,
				endsAtBoundary: false,
			},
		]);
	});

	it("extends state to timeline boundary when matching transition is outside recording", () => {
		const model = buildEventTimelineModel(
			[event("server_unmute", 5_000), event("self_mute", 8_000)],
			10_000,
		);
		const muteLane = model.lanes.find((lane) => lane.id === "mute");

		expect(muteLane?.intervals).toMatchObject([
			{
				startMs: 0,
				endMs: 5_000,
				label: "Server muted",
				startsAtBoundary: true,
				endsAtBoundary: false,
			},
			{
				startMs: 8_000,
				endMs: 10_000,
				label: "Muted",
				startsAtBoundary: false,
				endsAtBoundary: true,
			},
		]);
	});

	it("does not invent a recording pause before an unmatched resume", () => {
		const model = buildEventTimelineModel(
			[
				event("user_recording_pause", 1_000),
				event("user_recording_resume", 2_000),
				event("recording_resume", 4 * 3_600_000 + 38 * 60_000 + 11_000),
			],
			5 * 3_600_000,
		);
		const recordingLane = model.lanes.find((lane) => lane.id === "recording");

		expect(recordingLane?.intervals).toMatchObject([
			{
				startMs: 1_000,
				endMs: 2_000,
				label: "User recording paused",
			},
		]);
		expect(recordingLane?.points).toMatchObject([
			{
				offsetMs: 4 * 3_600_000 + 38 * 60_000 + 11_000,
				label: "Recording resumed",
			},
		]);
	});

	it("keeps an extra lifecycle resume as a point after a pause is closed", () => {
		const model = buildEventTimelineModel(
			[
				event("recording_pause", 1_000),
				event("recording_resume", 2_000),
				event("recording_resume", 3_000),
			],
			4_000,
		);
		const recordingLane = model.lanes.find((lane) => lane.id === "recording");

		expect(recordingLane?.intervals).toMatchObject([
			{ startMs: 1_000, endMs: 2_000, label: "Recording paused" },
		]);
		expect(recordingLane?.points).toMatchObject([
			{ offsetMs: 3_000, label: "Recording resumed" },
		]);
	});

	it("uses fixed semantic lanes for session, channel, connection, and unknown events", () => {
		const model = buildEventTimelineModel(
			[
				event("network_pause", 1_000, { source: "recording" }),
				event("channel_switch", 1_500, { source: "voice_state" }),
				event("handoff:failed", 1_600, { source: "voice_connection" }),
				event("mystery_event", 1_700),
				event("resume", 2_000, { source: "recording" }),
			],
			3_000,
		);

		expect(model.lanes.map((lane) => lane.id)).toEqual([
			"recording",
			"channel",
			"connection",
			"other",
		]);
		expect(model.lanes[0]?.intervals).toMatchObject([
			{ startMs: 1_000, endMs: 2_000, label: "Network pause" },
		]);
		expect(model.lanes[2]?.points[0]?.color).toBe("#ef4444");
	});

	it("drops events outside playable timeline", () => {
		const model = buildEventTimelineModel(
			[
				event("channel_join", -1),
				event("channel_switch", 500),
				event("channel_leave", 1_001),
			],
			1_000,
		);

		expect(model.totalEvents).toBe(1);
		expect(model.lanes[0]?.points).toHaveLength(1);
	});
});

describe("the bot's deafen", () => {
	const deafenLane = (events: AudioTimelineEvent[]) =>
		buildEventTimelineModel(events, 240_000).lanes.find(
			(lane) => lane.id === "deafen",
		);

	it("draws a span on its own track", () => {
		const lane = deafenLane([
			event("bot_deafened", 60_000, { source: "bot" }),
			event("bot_undeafened", 180_000, { source: "bot" }),
			event("self_deafen", 70_000),
			event("self_undeafen", 80_000),
		]);
		expect(lane?.trackCount).toBe(3);
		expect(lane?.intervals).toMatchObject([
			{ track: 2, startMs: 60_000, endMs: 180_000 },
			{ track: 1, startMs: 70_000, endMs: 80_000 },
		]);
		expect(lane?.intervals[0]?.label).toBe("Bot deafened (no audio)");
	});

	it("runs to the end while the bot stays deafened", () => {
		expect(deafenLane([event("bot_deafened", 0)])?.intervals).toMatchObject([
			{ startMs: 0, endMs: 240_000, endsAtBoundary: true },
		]);
	});

	it("opens a span when a leftover deafen could not be cleared", () => {
		expect(
			deafenLane([event("bot_deafen_clear_failed", 1_000)])?.intervals,
		).toMatchObject([{ startMs: 1_000, endMs: 240_000 }]);
	});

	it("marks a clear that follows no deafen, without a span from the start", () => {
		const lane = deafenLane([event("bot_undeafened", 500)]);
		expect(lane?.intervals).toEqual([]);
		expect(lane?.points).toMatchObject([{ label: "Bot undeafened" }]);
	});
});

describe("clusterTimelinePoints", () => {
	it("clusters only milestones that collide in screen space", () => {
		const model = buildEventTimelineModel(
			[
				event("channel_join", 1_000),
				event("channel_switch", 1_050),
				event("channel_leave", 3_000),
			],
			10_000,
		);
		const points = model.lanes.flatMap((lane) => lane.points);

		const clusters = clusterTimelinePoints(points, 10_000, 1_000, 14);

		expect(clusters.map((cluster) => cluster.points.length)).toEqual([2, 1]);
		expect(clusters[0]).toMatchObject({
			offsetMs: 1_025,
			startMs: 1_000,
			endMs: 1_050,
		});
	});
});

describe("formatTimelineOffset", () => {
	it("does not wrap recordings longer than one day", () => {
		expect(formatTimelineOffset(27 * 3_600_000 + 2 * 60_000 + 3_000)).toBe(
			"27:02:03",
		);
	});
});

it("renders a restart as one measured recording interruption", () => {
	const restart = event("recording_restart", 12000, {
		source: "recording",
		details: { duration_ms: 62512 },
	});
	const model = buildEventTimelineModel([restart], 90000);
	expect(model.totalEvents).toBe(1);
	expect(model.lanes[0]?.id).toBe("recording");
	expect(model.lanes[0]?.points).toHaveLength(0);
	expect(model.lanes[0]?.intervals).toHaveLength(1);
	expect(model.lanes[0]?.intervals[0]).toMatchObject({
		label: "Recording interrupted by restart",
		startMs: 12000,
		endMs: 74512,
	});
	expect(
		buildEventTimelineModel([restart], 20000).lanes[0]?.intervals[0],
	).toMatchObject({
		endMs: 20000,
		endsAtBoundary: true,
	});
});

it("keeps a restart with invalid timing as a point", () => {
	const model = buildEventTimelineModel(
		[event("recording_restart", 3000, { details: { duration_ms: -10 } })],
		9000,
	);
	expect(model.lanes[0]?.intervals).toHaveLength(0);
	expect(model.lanes[0]?.points[0]?.label).toBe(
		"Recording interrupted by restart",
	);
});
