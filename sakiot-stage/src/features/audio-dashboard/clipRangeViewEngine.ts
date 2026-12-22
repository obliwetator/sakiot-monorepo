import {
	type DragFeedback,
	ROLLING_EDGE_ZONE_PX,
	timeAtPointer,
	VIEW_DRAG_THRESHOLD_PX,
	type ViewDragKind,
	type ViewDragSession,
} from "./clipRangeDrag";
import type { ClipRangeEditorProps } from "./clipRangeEditorTypes";
import {
	advanceFineDrag,
	beginFineDrag,
	changedEdge,
	constrainFineDragToWindow,
	defaultDetailWindowMs,
	type FineDragState,
	initialDetailView,
	panWindowToInclude,
	precisionLensWindowMs,
	rollingEdgeStrength,
	selectionShiftedAsBand,
	shiftWindow,
	type TimeWindow,
	transformSelectionWithWindow,
	windowAround,
	windowCenter,
	zoomDetailWindow,
} from "./clipSelection";
import type { SessionSelection } from "./logicalSessionSelection";
import { PlaybackStore } from "./playbackStore";

const ROLLING_EDGE_MAX_PX_PER_SECOND = 240;

export type ClipRangeViewInputs = Pick<
	ClipRangeEditorProps,
	| "durationMs"
	| "initialFocusMs"
	| "onSeek"
	| "onSeekPreview"
	| "onSelectionChange"
	| "positionMs"
	| "selection"
>;

export interface ClipRangeViewSnapshot {
	/** The part of the recording the detail plot shows. */
	readonly view: TimeWindow;
	readonly plotWidthPx: number;
	/** The drag under way, of a selection edge or the playhead. */
	readonly dragFeedback: DragFeedback | null;
	readonly viewDragging: ViewDragKind | null;
}

interface Pointer {
	pointerId: number;
	clientX: number;
	clientY: number;
}

function sameRange(left: SessionSelection, right: SessionSelection): boolean {
	return left[0] === right[0] && left[1] === right[1];
}

/**
 * The detail view of the clip range editor: which part of the recording it
 * shows, and the gestures that pan it, zoom it, or scrub the playhead in it.
 * The selection belongs to the caller. Panning and zooming carry it along
 * through `onSelectionChange`, and a selection changed any other way brings
 * the view to the edge that moved.
 */
export class ClipRangeViewEngine extends PlaybackStore<ClipRangeViewSnapshot> {
	/** The view's width before a recording shorter than it narrows it. */
	private windowMs: number;
	/** The selection, ahead of the caller's while a gesture changes it. */
	private selection: SessionSelection;
	/** The selection this view last asked for; the view does not chase it. */
	private requestedSelection: SessionSelection | null = null;
	private awaitingInitialSelection: boolean;
	private drag: ViewDragSession | null = null;
	private edgeDriveFrame: number | null = null;
	private edgeDriveLastMs: number | null = null;

	constructor(private inputs: ClipRangeViewInputs) {
		const { durationMs, initialFocusMs, positionMs, selection } = inputs;
		const view = initialDetailView(
			selection,
			defaultDetailWindowMs(durationMs),
			durationMs,
			initialFocusMs ?? positionMs,
		);
		super({ view, plotWidthPx: 0, dragFeedback: null, viewDragging: null });
		this.windowMs = view.endMs - view.startMs;
		this.selection = selection;
		this.awaitingInitialSelection = selection[1] <= selection[0];
	}

	setInputs(inputs: ClipRangeViewInputs): void {
		const previous = this.inputs;
		this.inputs = inputs;
		if (inputs.selection !== previous.selection) {
			this.selection = inputs.selection;
		}
		if (
			inputs.selection !== previous.selection ||
			inputs.durationMs !== previous.durationMs ||
			inputs.initialFocusMs !== previous.initialFocusMs
		) {
			this.followSelection(previous.selection);
		}
	}

	/** Measures and listens on the detail plot until the returned cleanup. */
	attach(plot: HTMLElement): () => void {
		this.publish({ plotWidthPx: plot.clientWidth });
		const observer = new ResizeObserver((entries) => {
			this.publish({ plotWidthPx: entries[0]?.contentRect.width ?? 0 });
		});
		observer.observe(plot);
		// Ctrl/⌘ so an ordinary scroll past a widget in the middle of a long page
		// still scrolls the page. Registered by hand because React attaches wheel
		// listeners passively, where preventDefault does nothing.
		const onWheel = (event: WheelEvent) => {
			if (event.deltaY === 0 || !(event.ctrlKey || event.metaKey)) return;
			event.preventDefault();
			this.zoom(event.deltaY < 0 ? 1 : -1);
		};
		plot.addEventListener("wheel", onWheel, { passive: false });
		return () => {
			observer.disconnect();
			plot.removeEventListener("wheel", onWheel);
			this.stopEdgeDrive();
		};
	}

	readonly setDragFeedback = (dragFeedback: DragFeedback | null): void => {
		this.publish({ dragFeedback });
	};

	/** Zooming keeps the centre, so the moment being looked at stays put. */
	readonly zoom = (direction: 1 | -1): void => {
		const { durationMs } = this.inputs;
		const windowMs = zoomDetailWindow(
			this.windowMs,
			direction,
			defaultDetailWindowMs(durationMs),
		);
		if (windowMs === this.windowMs) return;
		const { view } = this.snapshot;
		const nextView = windowAround(
			windowCenter(view),
			Math.min(windowMs, Math.max(durationMs, 1)),
			durationMs,
		);
		this.windowMs = windowMs;
		this.carrySelection(this.selection, view, nextView);
		this.publish({ view: nextView });
	};

	/** Starts a pan of the overview, or a scrub of the playhead in the detail. */
	beginViewDrag(
		kind: ViewDragKind,
		pointer: Pointer,
		plot: { left: number; width: number },
	): void {
		const { durationMs } = this.inputs;
		const { view } = this.snapshot;
		const widthPx = Math.max(1, plot.width);
		let origin = view;
		let originSelection = this.selection;
		if (kind === "overview") {
			const pointerMs = ((pointer.clientX - plot.left) / widthPx) * durationMs;
			if (pointerMs < view.startMs || pointerMs > view.endMs) {
				origin = windowAround(pointerMs, view.endMs - view.startMs, durationMs);
				originSelection = this.carrySelection(originSelection, view, origin);
			}
		}
		const drag: ViewDragSession = {
			kind,
			pointerId: pointer.pointerId,
			startXPx: pointer.clientX,
			startYPx: pointer.clientY,
			pointerXPx: pointer.clientX,
			pointerYPx: pointer.clientY,
			leftPx: plot.left,
			widthPx,
			msPerPx:
				(kind === "overview" ? durationMs : view.endMs - view.startMs) /
				widthPx,
			origin,
			originSelection,
			moved: false,
		};
		this.drag = drag;
		this.publish({ view: origin, viewDragging: kind });
		if (kind === "detail") {
			this.scrub(
				drag,
				beginFineDrag(
					pointer.clientX,
					timeAtPointer(pointer.clientX, plot.left, widthPx, origin),
				),
			);
		}
	}

	/** True when the pointer is the one dragging the view. */
	moveViewDrag(pointer: Pointer): boolean {
		const drag = this.drag;
		if (!drag || drag.pointerId !== pointer.pointerId) return false;
		const { durationMs } = this.inputs;
		const deltaPx = pointer.clientX - drag.startXPx;
		if (drag.kind === "overview") {
			if (!drag.moved && Math.abs(deltaPx) < VIEW_DRAG_THRESHOLD_PX) {
				return true;
			}
			drag.moved = true;
			const view = shiftWindow(drag.origin, deltaPx * drag.msPerPx, durationMs);
			this.carrySelection(drag.originSelection, drag.origin, view);
			this.publish({ view });
			return true;
		}
		if (!drag.fine) return true;
		this.stopEdgeDrive();
		drag.pointerXPx = pointer.clientX;
		drag.pointerYPx = pointer.clientY;
		const { state } = advanceFineDrag(drag.fine, {
			xPx: pointer.clientX,
			dyPx: pointer.clientY - drag.startYPx,
			msPerPx: drag.msPerPx,
		});
		if (state.multiplier <= 1) {
			drag.fineRange = undefined;
		} else if (!drag.fineRange) {
			const lens = windowAround(
				state.lensAnchorMs,
				precisionLensWindowMs(drag.origin.endMs - drag.origin.startMs, 10),
				durationMs,
			);
			drag.fineRange = {
				startMs: Math.max(lens.startMs, drag.origin.startMs),
				endMs: Math.min(lens.endMs, drag.origin.endMs),
			};
		}
		this.scrub(
			drag,
			constrainFineDragToWindow(state, drag.fineRange ?? drag.origin),
		);
		if (this.edgeDriveStrength(drag) !== 0) this.startEdgeDrive();
		return true;
	}

	/** Ends the drag where the pointer let go; false for another pointer. */
	finishViewDrag(pointer: Pointer): boolean {
		const drag = this.drag;
		if (!drag || !this.ownsViewDrag(pointer)) return false;
		if (drag.kind === "detail") this.moveViewDrag(pointer);
		this.endViewDrag();
		if (drag.kind === "detail") {
			this.inputs.onSeek(
				drag.fine?.valueMs ??
					timeAtPointer(
						pointer.clientX,
						drag.leftPx,
						drag.widthPx,
						drag.origin,
					),
			);
		}
		return true;
	}

	ownsViewDrag(pointer: { pointerId: number }): boolean {
		return this.drag?.pointerId === pointer.pointerId;
	}

	/** Drops the drag under way, if any, leaving the playhead where it was. */
	readonly endViewDrag = (): void => {
		const drag = this.drag;
		if (!drag) return;
		this.stopEdgeDrive();
		this.drag = null;
		if (drag.kind === "detail") {
			this.inputs.onSeekPreview?.(null);
			this.publish({ dragFeedback: null });
		}
		this.publish({ viewDragging: null });
	};

	/**
	 * The view chases whichever edge just moved, wherever it moved from: an in
	 * point set by the I key hours away lands the same as one nudged by 0.1s.
	 */
	private followSelection(previous: SessionSelection): void {
		const { durationMs, initialFocusMs, positionMs, selection } = this.inputs;
		const requested =
			this.requestedSelection !== null &&
			sameRange(this.requestedSelection, selection);
		if (requested) this.requestedSelection = null;
		if (this.awaitingInitialSelection && selection[1] > selection[0]) {
			this.awaitingInitialSelection = false;
			const view = initialDetailView(
				selection,
				defaultDetailWindowMs(durationMs),
				durationMs,
				initialFocusMs ?? positionMs,
			);
			this.windowMs = view.endMs - view.startMs;
			this.publish({ view });
			return;
		}
		const { view } = this.snapshot;
		const width = Math.min(this.windowMs, Math.max(durationMs, 1));
		if (Math.abs(view.endMs - view.startMs - width) > 0.5) {
			this.publish({
				view: windowAround(windowCenter(view), width, durationMs),
			});
			return;
		}
		// A selection covering the whole recording is a reset, not an edit (it is
		// what a freshly loaded session starts on), so it parks the view on the
		// playhead rather than chasing an edge nobody placed.
		if (selection[0] <= 0 && selection[1] >= durationMs) {
			this.publish({ view: windowAround(positionMs, width, durationMs) });
			return;
		}
		// Whole-band drags stop at the visible boundaries; they must not make the
		// detail viewport chase the selection while it is being moved.
		if (requested || selectionShiftedAsBand(previous, selection)) return;
		const moved = changedEdge(previous, selection);
		if (moved === null) return;
		this.publish({
			view: panWindowToInclude(
				view,
				moved === "start" ? selection[0] : selection[1],
				durationMs,
			),
		});
	}

	/** Keeps the selection where it was within a view that moves or zooms. */
	private carrySelection(
		selection: SessionSelection,
		from: TimeWindow,
		to: TimeWindow,
	): SessionSelection {
		const next = transformSelectionWithWindow(selection, from, to);
		if (!sameRange(next, this.selection)) {
			this.selection = next;
			this.requestedSelection = next;
			this.inputs.onSelectionChange(next);
		}
		return next;
	}

	/** Moves the playhead of a detail drag and shows where it is. */
	private scrub(drag: ViewDragSession, fine: FineDragState): void {
		drag.fine = fine;
		this.publish({
			dragFeedback: {
				kind: { type: "playhead" },
				multiplier: fine.multiplier,
				valueMs: fine.valueMs,
				originMs: fine.originMs,
				lensAnchorMs: fine.lensAnchorMs,
				dyPx: drag.pointerYPx - drag.startYPx,
				startYPx: drag.startYPx,
				pointerXPx: drag.pointerXPx,
				pointerYPx: drag.pointerYPx,
				plotLeftPx: drag.leftPx,
				plotWidthPx: drag.widthPx,
				limitWindow: drag.fineRange,
			},
		});
		(this.inputs.onSeekPreview ?? this.inputs.onSeek)(fine.valueMs);
	}

	/**
	 * How hard a fine drag held near the plot's edge pushes the playhead on,
	 * from -1 to 1; 0 when the pointer moves it alone.
	 */
	private edgeDriveStrength(drag: ViewDragSession): number {
		if (!drag.fine || drag.fine.multiplier <= 1) return 0;
		return rollingEdgeStrength(
			drag.pointerXPx,
			drag.leftPx,
			drag.widthPx,
			ROLLING_EDGE_ZONE_PX,
		);
	}

	private startEdgeDrive(): void {
		if (this.edgeDriveFrame !== null) return;
		this.edgeDriveLastMs = null;
		this.edgeDriveFrame = requestAnimationFrame(this.driveEdge);
	}

	private stopEdgeDrive(): void {
		if (this.edgeDriveFrame !== null) cancelAnimationFrame(this.edgeDriveFrame);
		this.edgeDriveFrame = null;
		this.edgeDriveLastMs = null;
	}

	private readonly driveEdge = (timestampMs: number): void => {
		this.edgeDriveFrame = null;
		const drag = this.drag;
		const fine = drag?.fine;
		const strength = drag ? this.edgeDriveStrength(drag) : 0;
		if (!drag || !fine || strength === 0) {
			this.edgeDriveLastMs = null;
			return;
		}
		const elapsedMs = Math.min(
			50,
			Math.max(0, timestampMs - (this.edgeDriveLastMs ?? timestampMs)),
		);
		this.edgeDriveLastMs = timestampMs;
		const pushedMs =
			(strength *
				ROLLING_EDGE_MAX_PX_PER_SECOND *
				drag.msPerPx *
				(elapsedMs / 1_000)) /
			fine.multiplier;
		const next = constrainFineDragToWindow(
			{ ...fine, valueMs: fine.valueMs + pushedMs },
			drag.fineRange ?? drag.origin,
		);
		// Nothing left to push: the playhead reached the end of its range.
		if (next.valueMs === fine.valueMs && elapsedMs > 0) {
			this.edgeDriveLastMs = null;
			return;
		}
		this.scrub(drag, next);
		this.edgeDriveFrame = requestAnimationFrame(this.driveEdge);
	};
}
