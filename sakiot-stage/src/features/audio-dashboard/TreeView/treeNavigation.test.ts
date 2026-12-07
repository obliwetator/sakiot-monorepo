import { describe, expect, it } from "bun:test";
import type { Dirs } from "../../../Constants";
import { audioTreeRouteState, recordingTreeRoutes } from "./treeNavigation";

const olderTimestamp = Date.UTC(2026, 6, 14, 12, 0, 0);
const newerTimestamp = Date.UTC(2026, 6, 15, 12, 0, 0);
const olderSession = {
	channel_id: "20",
	file: `${olderTimestamp}-session-user.ogg`,
	recording_session_id: "373",
};
const newerSession = {
	channel_id: "21",
	file: `${newerTimestamp}-user name.ogg`,
	recording_session_id: "374/x",
};
const data: Dirs[] = [
	{
		year: 2026,
		months: { 7: [olderSession, newerSession] },
	},
];
const newestDay = [
	"2026",
	"2026-7",
	`2026-7-${new Date(newerTimestamp).getDate()}`,
];

describe("audioTreeRouteState", () => {
	it("expands to and selects a logical session from its URL", () => {
		expect(audioTreeRouteState(data, { session_id: "373" })).toEqual({
			expandedItems: [
				"2026",
				"2026-7",
				`2026-7-${new Date(olderTimestamp).getDate()}`,
			],
			selectedItemId: "recording-session:373",
		});
	});

	it("opens the newest day when the URL names no session", () => {
		expect(audioTreeRouteState(data, {})).toEqual({
			expandedItems: newestDay,
			selectedItemId: null,
		});
	});

	it("opens the newest day when the URL's session is not in the tree", () => {
		expect(audioTreeRouteState(data, { session_id: "999" })).toEqual({
			expandedItems: newestDay,
			selectedItemId: null,
		});
	});
});

describe("recordingTreeRoutes", () => {
	it("maps every session to its encoded dashboard route", () => {
		const routes = recordingTreeRoutes(data, "guild/one");
		expect(Object.fromEntries(routes)).toEqual({
			"recording-session:373": "/dashboard/guild%2Fone/audio/session/373",
			"recording-session:374%2Fx":
				"/dashboard/guild%2Fone/audio/session/374%2Fx",
		});
	});
});
