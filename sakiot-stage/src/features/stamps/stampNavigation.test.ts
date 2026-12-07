import { describe, expect, it } from "bun:test";
import { buildStampPlaybackTarget } from "./stampNavigation";

describe("buildStampPlaybackTarget", () => {
	it("opens logical session using session-relative time", () => {
		expect(
			buildStampPlaybackTarget(
				{
					stamp_ts: 12_000,
					offset_ms: 500,
					recording_session_id: "373",
					session_started_at_ms: 1_000,
				},
				"10",
			),
		).toEqual({
			path: "/dashboard/10/audio/session/373?t=11.5&clip=stamp",
			relativeSeconds: 11.5,
		});
	});

	it("returns null for a stamp without a session", () => {
		expect(
			buildStampPlaybackTarget({ stamp_ts: 12_000, offset_ms: 0 }, "10"),
		).toBeNull();
	});

	it("returns null when the session's start is unknown", () => {
		expect(
			buildStampPlaybackTarget(
				{ stamp_ts: 12_000, offset_ms: 0, recording_session_id: "373" },
				"10",
			),
		).toBeNull();
	});
});
