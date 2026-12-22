import { describe, expect, test } from "bun:test";
import type { SessionDeepLink } from "./logicalSessionPlaybackState";
import type { SessionSelection } from "./logicalSessionSelection";
import {
	type SelectionPlayer,
	SessionSelectionEngine,
} from "./sessionSelectionEngine";

const SESSION_MS = 600_000;
const SILENCE_FREE_MS = 200_000;

/** A player that records what it is told and stays where it is put. */
class FakePlayer implements SelectionPlayer {
	positionMs = 0;
	durationMs = 0;
	calls: unknown[][] = [];
	getSnapshot() {
		return { positionMs: this.positionMs, durationMs: this.durationMs };
	}
	setSeekPreviewMs(positionMs: number | null) {
		this.calls.push(["preview position", positionMs]);
	}
	startAt(positionMs: number, autoplay: boolean) {
		this.positionMs = positionMs;
		this.calls.push(["start", positionMs, autoplay]);
	}
	seek(positionMs: number, selection: SessionSelection, loop: boolean) {
		this.positionMs = positionMs;
		this.calls.push(["seek", positionMs, selection, loop]);
	}
	togglePlay(selection: SessionSelection, loop: boolean) {
		this.calls.push(["toggle", selection, loop]);
	}
	togglePreview(selection: SessionSelection, loop: boolean) {
		this.calls.push(["preview", selection, loop]);
	}
	updateLoop(enabled: boolean, selection: SessionSelection) {
		this.calls.push(["loop", enabled, selection]);
	}
	clearBound() {
		this.calls.push(["clear bound"]);
	}
	stop() {
		this.calls.push(["stop"]);
	}
}

function setUp(deepLink: SessionDeepLink | null = null) {
	const engine = new SessionSelectionEngine();
	const normal = new FakePlayer();
	const silence = new FakePlayer();
	engine.setPlayers({ normal, silence });
	const load = (
		patch: { durationMs?: number; silenceMs?: number; sessionId?: string } = {},
	) => {
		const {
			durationMs = SESSION_MS,
			silenceMs = 0,
			sessionId = "session",
		} = patch;
		silence.durationMs = silenceMs;
		return engine.setSession({
			sessionId,
			manifest: { recordingSessionId: sessionId, durationMs },
			silenceDurationMs: silenceMs,
			deepLink,
		});
	};
	return { engine, normal, silence, load };
}

function key(
	value: string,
	modifiers: Partial<KeyboardEvent> = {},
): Parameters<SessionSelectionEngine["handleShortcut"]>[0] {
	return {
		key: value,
		code: value === " " ? "Space" : "",
		repeat: false,
		ctrlKey: false,
		metaKey: false,
		altKey: false,
		shiftKey: false,
		...modifiers,
	};
}

describe("SessionSelectionEngine ranges", () => {
	test("a range set by hand survives a session that keeps growing", () => {
		const { engine, load } = setUp();
		load();
		engine.changeSelection([10_000, 20_000]);
		load({ durationMs: SESSION_MS + 5_000 });
		expect(engine.getSnapshot().selection).toEqual([10_000, 20_000]);
	});

	test("another session starts on its own default range", () => {
		const { engine, load } = setUp();
		load();
		const initial = engine.getSnapshot().selection;
		engine.changeSelection([10_000, 20_000]);
		load({ sessionId: "other" });
		expect(engine.getSnapshot().selection).toEqual(initial);
	});

	test("each tab keeps its own range", () => {
		const { engine, normal, load } = setUp();
		load({ silenceMs: SILENCE_FREE_MS });
		engine.changeSelection([10_000, 20_000]);
		engine.changeLoopSelection(true);
		engine.selectPlaybackTab("silence");
		expect(normal.calls.at(-1)).toEqual(["stop"]);
		expect(engine.getSnapshot()).toMatchObject({
			playbackTab: "silence",
			loopSelection: false,
		});
		engine.changeSelection([1_000, 2_000]);
		engine.selectPlaybackTab("normal");
		expect(engine.getSnapshot().selection).toEqual([10_000, 20_000]);
		engine.selectPlaybackTab("silence");
		expect(engine.getSnapshot().selection).toEqual([1_000, 2_000]);
	});

	test("an edge the playhead cannot set explains itself and changes nothing", () => {
		const { engine, normal, load } = setUp();
		load();
		engine.changeSelection([10_000, 20_000]);
		normal.positionMs = 30_000;
		engine.setSelectionEdgeFromPlayhead("start");
		expect(engine.getSnapshot().selection).toEqual([10_000, 20_000]);
		expect(engine.getSnapshot().selectionHint).toContain("right edge");
		engine.setSelectionEdgeFromPlayhead("end");
		expect(engine.getSnapshot()).toMatchObject({
			selection: [10_000, 30_000],
			selectionHint: null,
		});
	});

	test("an empty range cannot loop", () => {
		const { engine, normal, load } = setUp();
		load();
		engine.changeSelection([10_000, 10_000]);
		engine.changeLoopSelection(true);
		expect(engine.getSnapshot().loopSelection).toBe(false);
		expect(normal.calls).toEqual([]);
	});
});

describe("SessionSelectionEngine deep links", () => {
	test("a stamp drafts a clip around itself, once", () => {
		const { engine, normal, load } = setUp({
			positionMs: 300_000,
			fromStamp: true,
			silenceFree: false,
		});
		expect(load()).toBe(true);
		const { selection } = engine.getSnapshot();
		expect(selection[0]).toBeLessThan(300_000);
		expect(selection[1]).toBeGreaterThan(selection[0]);
		expect(normal.calls).toEqual([["clear bound"], ["start", 300_000, false]]);
		// The session grows: the link was followed already.
		expect(load({ durationMs: SESSION_MS + 5_000 })).toBe(false);
		expect(normal.calls).toHaveLength(2);
		engine.changeSelection([0, 1_000]);
		engine.resetSelection();
		expect(engine.getSnapshot().selection).toEqual(selection);
	});

	test("a silence-free link waits for that media's duration", () => {
		const { normal, silence, load } = setUp({
			positionMs: 250_000,
			fromStamp: false,
			silenceFree: true,
		});
		load();
		expect(silence.calls).toEqual([]);
		load({ silenceMs: SILENCE_FREE_MS });
		expect(silence.calls).toEqual([["start", SILENCE_FREE_MS, false]]);
		expect(normal.calls).toEqual([]);
	});
});

describe("SessionSelectionEngine shortcuts", () => {
	test("Space and the arrows drive the visible tab's player", () => {
		const { engine, normal, silence, load } = setUp();
		load({ silenceMs: SILENCE_FREE_MS });
		engine.selectPlaybackTab("silence");
		normal.calls = [];
		const { selection } = engine.getSnapshot();
		expect(engine.handleShortcut(key(" "))).toBe(true);
		expect(engine.handleShortcut(key(" ", { repeat: true }))).toBe(true);
		engine.handleShortcut(key("ArrowRight"));
		engine.handleShortcut(key("ArrowRight", { ctrlKey: true }));
		engine.handleShortcut(key("ArrowLeft"));
		expect(silence.calls).toEqual([
			["toggle", selection, false],
			["seek", 5_000, selection, false],
			["seek", 35_000, selection, false],
			["seek", 30_000, selection, false],
		]);
		expect(normal.calls).toEqual([]);
	});

	test("they follow another player until it goes away or the tab changes", () => {
		const { engine, normal, load } = setUp();
		load({ silenceMs: SILENCE_FREE_MS });
		const seeks: number[] = [];
		const mix = {
			id: "mix",
			toggle: () => {},
			seek: (positionMs: number) => seeks.push(positionMs),
			position: () => 60_000,
		};
		engine.rememberPlayback(mix);
		engine.handleShortcut(key("ArrowRight"));
		expect(seeks).toEqual([65_000]);
		engine.forgetPlayback("another");
		engine.handleShortcut(key("ArrowLeft"));
		expect(seeks).toEqual([65_000, 55_000]);
		engine.forgetPlayback("mix");
		engine.handleShortcut(key("ArrowRight"));
		expect(seeks).toHaveLength(2);
		expect(normal.positionMs).toBe(5_000);
	});

	test("arrows seek finely while a stamp's clip is trimmed", () => {
		const { engine, normal, load } = setUp({
			positionMs: 300_000,
			fromStamp: true,
			silenceFree: false,
		});
		load();
		engine.handleShortcut(key("ArrowRight"));
		expect(normal.positionMs).toBe(300_100);
	});

	test("other keys and Alt+arrow are left alone", () => {
		const { engine, load } = setUp();
		load();
		expect(engine.handleShortcut(key("x"))).toBe(false);
		expect(engine.handleShortcut(key("ArrowLeft", { altKey: true }))).toBe(
			false,
		);
	});
});
