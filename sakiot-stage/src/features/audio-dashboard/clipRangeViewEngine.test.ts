import { afterEach, beforeEach, describe, expect, spyOn, test } from "bun:test";
import { ROLLING_EDGE_ZONE_PX } from "./clipRangeDrag";
import {
	ClipRangeViewEngine,
	type ClipRangeViewInputs,
} from "./clipRangeViewEngine";
import {
	FINE_DRAG_START_PX,
	type TimeWindow,
	windowFraction,
} from "./clipSelection";
import type { SessionSelection } from "./logicalSessionSelection";

const DURATION_MS = 1_000_000;
const PLOT = { left: 100, width: 1_000 };

/** The engine with a caller that applies the selections it asks for. */
function setUp(patch: Partial<ClipRangeViewInputs> = {}) {
	const seeks: number[] = [];
	const previews: (number | null)[] = [];
	const selections: SessionSelection[] = [];
	let inputs: ClipRangeViewInputs = {
		durationMs: DURATION_MS,
		selection: [100_000, 120_000],
		positionMs: 0,
		onSeek: (positionMs) => seeks.push(positionMs),
		onSeekPreview: (positionMs) => previews.push(positionMs),
		onSelectionChange: (selection) => {
			selections.push(selection);
			inputs = { ...inputs, selection };
		},
		...patch,
	};
	const engine = new ClipRangeViewEngine(inputs);
	const render = (next: Partial<ClipRangeViewInputs> = {}) => {
		inputs = { ...inputs, ...next };
		engine.setInputs(inputs);
		return engine.getSnapshot().view;
	};
	return { engine, render, seeks, previews, selections };
}

const at = (clientX: number, clientY = 0) => ({
	pointerId: 1,
	clientX,
	clientY,
});
/** Where a selection's edges fall in a view, from 0 to 1. */
const placeIn = (view: TimeWindow, selection: SessionSelection | undefined) =>
	(selection ?? []).map((edgeMs) => windowFraction(edgeMs, view).toFixed(9));

let frames: FrameRequestCallback[] = [];
const spies: { mockRestore(): void }[] = [];
beforeEach(() => {
	frames = [];
	globalThis.requestAnimationFrame ??= () => 0;
	globalThis.cancelAnimationFrame ??= () => {};
	spies.push(
		spyOn(globalThis, "requestAnimationFrame").mockImplementation((frame) =>
			frames.push(frame),
		),
		spyOn(globalThis, "cancelAnimationFrame").mockImplementation((handle) => {
			frames[handle - 1] = () => {};
		}),
	);
});
afterEach(() => {
	for (const spy of spies.splice(0)) spy.mockRestore();
});

describe("ClipRangeViewEngine view", () => {
	test("opens on the selection", () => {
		const { view } = setUp().engine.getSnapshot();
		expect(view).toEqual({ startMs: 60_000, endMs: 160_000 });
	});

	test("follows the edge that moved, but not a band or the playhead", () => {
		const { render } = setUp();
		const opened = render();
		expect(render({ positionMs: 390_000 })).toEqual(opened);
		expect(render({ selection: [130_000, 150_000] })).toEqual(opened);
		const followed = render({ selection: [130_000, 300_000] });
		expect(followed.endMs).toBeGreaterThan(300_000);
		expect(followed.endMs - followed.startMs).toBe(100_000);
	});

	test("a selection of the whole recording parks the view on the playhead", () => {
		const { render } = setUp();
		expect(
			render({ positionMs: 200_000, selection: [0, DURATION_MS] }),
		).toEqual({ startMs: 150_000, endMs: 250_000 });
	});

	test("the first selection of a session that just loaded opens the view", () => {
		const { render } = setUp({ selection: [0, 0], durationMs: 0 });
		expect(
			render({ selection: [100_000, 120_000], durationMs: DURATION_MS }),
		).toEqual({ startMs: 60_000, endMs: 160_000 });
	});

	test("zooming keeps the centre and the selection's place in the view", () => {
		const { engine, render, selections } = setUp();
		const before = engine.getSnapshot().view;
		engine.zoom(1);
		const zoomed = engine.getSnapshot().view;
		expect(zoomed.endMs - zoomed.startMs).toBeLessThan(100_000);
		expect((zoomed.startMs + zoomed.endMs) / 2).toBe(110_000);
		expect(selections).toHaveLength(1);
		expect(placeIn(zoomed, selections[0])).toEqual(
			placeIn(before, [100_000, 120_000]),
		);
		// The selection the zoom asked for does not move the view again.
		expect(render()).toEqual(zoomed);
	});
});

describe("ClipRangeViewEngine drags", () => {
	test("panning the overview carries the selection along", () => {
		const { engine, render, selections } = setUp();
		// A second per pixel, grabbed inside the view.
		engine.beginViewDrag("overview", at(200), PLOT);
		expect(engine.getSnapshot().viewDragging).toBe("overview");
		expect(engine.moveViewDrag(at(202))).toBe(true);
		expect(selections).toEqual([]);
		engine.moveViewDrag(at(300));
		expect(render()).toEqual({ startMs: 160_000, endMs: 260_000 });
		expect(selections).toEqual([[200_000, 220_000]]);
		expect(engine.finishViewDrag(at(300))).toBe(true);
		expect(engine.getSnapshot().viewDragging).toBeNull();
	});

	test("pressing the overview outside the view brings the view there", () => {
		const { engine } = setUp();
		engine.beginViewDrag("overview", at(850), PLOT);
		expect(engine.getSnapshot().view).toEqual({
			startMs: 700_000,
			endMs: 800_000,
		});
	});

	test("scrubbing previews the playhead and seeks where it is let go", () => {
		const { engine, previews, seeks } = setUp();
		// 100 ms per pixel over a view that starts at 60 s.
		engine.beginViewDrag("detail", at(200), PLOT);
		engine.moveViewDrag(at(300));
		expect(seeks).toEqual([]);
		engine.finishViewDrag(at(400));
		expect(previews).toEqual([70_000, 80_000, 90_000, null]);
		expect(seeks).toEqual([90_000]);
		expect(engine.getSnapshot()).toMatchObject({
			dragFeedback: null,
			viewDragging: null,
		});
	});

	test("a cancelled scrub never seeks", () => {
		const { engine, previews, seeks } = setUp();
		engine.beginViewDrag("detail", at(200), PLOT);
		engine.endViewDrag();
		expect(previews).toEqual([70_000, null]);
		expect(seeks).toEqual([]);
		expect(engine.finishViewDrag(at(200))).toBe(false);
	});

	test("another pointer cannot move or end the drag", () => {
		const { engine } = setUp();
		engine.beginViewDrag("detail", at(200), PLOT);
		const other = { ...at(300), pointerId: 2 };
		expect(engine.moveViewDrag(other)).toBe(false);
		expect(engine.finishViewDrag(other)).toBe(false);
		expect(engine.ownsViewDrag(at(0))).toBe(true);
	});

	test("a fine scrub held at the edge keeps going until it is let go", () => {
		const { engine, previews } = setUp();
		const right = PLOT.left + PLOT.width;
		engine.beginViewDrag("detail", at(right - ROLLING_EDGE_ZONE_PX, 500), PLOT);
		engine.moveViewDrag(at(right - 1, 500 - FINE_DRAG_START_PX - 1));
		expect(frames).toHaveLength(1);
		frames[0]?.(1_000);
		const started = previews.at(-1) ?? 0;
		frames[1]?.(1_040);
		expect(previews.at(-1)).toBeGreaterThan(started);
		engine.finishViewDrag(at(right - 1, 500 - FINE_DRAG_START_PX - 1));
		expect(previews.at(-1)).toBeNull();
		const reported = previews.length;
		for (const frame of frames.slice(2)) frame(1_080);
		expect(previews).toHaveLength(reported);
	});
});
