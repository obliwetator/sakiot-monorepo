import {
	type KeyboardEvent as ReactKeyboardEvent,
	type PointerEvent as ReactPointerEvent,
	useEffect,
	useRef,
	useState,
	useSyncExternalStore,
} from "react";
import { usePointerDrag } from "../../shared/pointerDrag";
import {
	computeSelectionDrag,
	type DragKind,
	ROLLING_EDGE_ZONE_PX,
	type SelectionDragState,
	selectionDragFeedback,
	timeAtPointer,
	type ViewDragKind,
} from "./clipRangeDrag";
import type { ClipRangeEditorProps } from "./clipRangeEditorTypes";
import { ClipRangeViewEngine } from "./clipRangeViewEngine";
import {
	beginFineDrag,
	canSetSelectionEdge,
	nearestSelectionEdge,
	nudgeEdge,
	precisionLensWindowMs,
	precisionZoneBounds,
	rollingEdgeStrength,
	rollingRulerWindow,
	type SelectionEdge,
	selectionWindowGeometry,
	setNearestSelectionEdge,
	ULTRA_FINE_DRAG_START_PX,
	windowAround,
	windowFraction,
	windowMsPerPixel,
} from "./clipSelection";
import { isValidClipSelection } from "./logicalSessionSelection";
import { useSessionWaveformPeaks } from "./WaveformCanvas";

const KEY_NUDGE_MS = 100;
const KEY_NUDGE_COARSE_MS = 1_000;
const PRECISE_AXIS_WINDOW_MS = 120_000;

/**
 * React adapter for {@link ClipRangeViewEngine}, plus the drags of the
 * selection itself and the geometry the editor draws.
 */
export function useClipRangeViewport(props: ClipRangeEditorProps) {
	const { durationMs, onSelectionChange, selection } = props;
	const plotRef = useRef<HTMLDivElement | null>(null);
	const [engine] = useState(() => new ClipRangeViewEngine(props));
	const { dragFeedback, plotWidthPx, view, viewDragging } =
		useSyncExternalStore(engine.subscribe, engine.getSnapshot);
	const { setDragFeedback, zoom } = engine;
	const msPerPx = windowMsPerPixel(view, plotWidthPx);

	useEffect(() => {
		engine.setInputs(props);
	}, [engine, props]);
	useEffect(() => {
		if (plotRef.current) return engine.attach(plotRef.current);
	}, [engine]);

	const selectionDrag = usePointerDrag<SelectionDragState>({
		compute: (ghost, event) => {
			const next = computeSelectionDrag(
				ghost,
				event,
				msPerPx,
				durationMs,
				plotRef.current?.getBoundingClientRect().bottom ?? null,
			);
			setDragFeedback(selectionDragFeedback(next, event));
			return next;
		},
		onCommit: ({ ghost, pointerX }) => {
			setDragFeedback(null);
			commitSelectionDrag(ghost, pointerX);
		},
		onCancel: () => {
			setDragFeedback(null);
		},
	});
	const commitSelectionDrag = (drag: SelectionDragState, pointerX: number) => {
		if (drag.kind.type === "band" && !drag.moved) {
			const positionMs = timeAtPointer(
				pointerX,
				drag.plotLeftPx,
				drag.plotWidthPx,
				view,
			);
			props.onSeek(positionMs);
			onSelectionChange(
				setNearestSelectionEdge(drag.origin, positionMs, durationMs),
			);
			return;
		}
		if (
			drag.moved &&
			drag.valid &&
			(drag.selection[0] !== drag.origin[0] ||
				drag.selection[1] !== drag.origin[1])
		) {
			onSelectionChange(drag.selection);
		}
	};

	// The precision zones use viewport coordinates captured when the drag starts.
	// If any scroll container moves, finish the gesture so the guide cannot float
	// over content that is no longer underneath its handle.
	const cancelSelectionDrag = selectionDrag.cancel;
	useEffect(() => {
		const cancelDrags = () => {
			cancelSelectionDrag();
			engine.endViewDrag();
		};
		const cancelOnEscape = (event: KeyboardEvent) => {
			if (event.key === "Escape") cancelDrags();
		};
		globalThis.addEventListener("scroll", cancelDrags, {
			capture: true,
			passive: true,
		});
		globalThis.addEventListener("keydown", cancelOnEscape);
		return () => {
			globalThis.removeEventListener("scroll", cancelDrags, { capture: true });
			globalThis.removeEventListener("keydown", cancelOnEscape);
		};
	}, [cancelSelectionDrag, engine]);

	const { peaks } = useSessionWaveformPeaks(
		props.sessionId,
		props.silenceFree ?? false,
	);
	const displaySelection = selectionDrag.snapshot?.ghost.selection ?? selection;
	const selectionMs = displaySelection[1] - displaySelection[0];
	const valid = isValidClipSelection(displaySelection);
	const dragInvalid = selectionDrag.snapshot
		? !selectionDrag.snapshot.ghost.valid
		: false;
	const suggestedEdge = nearestSelectionEdge(
		displaySelection,
		props.positionMs,
	);
	const canSetStart = canSetSelectionEdge(
		displaySelection,
		"start",
		props.positionMs,
	);
	const canSetEnd = canSetSelectionEdge(
		displaySelection,
		"end",
		props.positionMs,
	);
	const startFraction = windowFraction(displaySelection[0], view);
	const endFraction = windowFraction(displaySelection[1], view);
	const selectionGeometry = selectionWindowGeometry(displaySelection, view);
	const playheadFraction = windowFraction(props.positionMs, view);
	const stampFraction =
		props.initialFocusMs === undefined
			? null
			: windowFraction(props.initialFocusMs, view);
	const preciseAxis = view.endMs - view.startMs <= PRECISE_AXIS_WINDOW_MS;
	const unconstrainedFineLimitWindow =
		dragFeedback && dragFeedback.multiplier > 1
			? windowAround(
					dragFeedback.lensAnchorMs,
					precisionLensWindowMs(
						view.endMs - view.startMs,
						dragFeedback.multiplier,
					),
					durationMs,
				)
			: null;
	const fineLimitWindow = dragFeedback?.limitWindow
		? dragFeedback.limitWindow
		: unconstrainedFineLimitWindow && dragFeedback?.kind.type === "playhead"
			? {
					startMs: Math.max(unconstrainedFineLimitWindow.startMs, view.startMs),
					endMs: Math.min(unconstrainedFineLimitWindow.endMs, view.endMs),
				}
			: unconstrainedFineLimitWindow;
	const fineWindow =
		fineLimitWindow && dragFeedback?.kind.type === "playhead"
			? rollingRulerWindow(
					fineLimitWindow,
					dragFeedback.valueMs,
					(dragFeedback.pointerXPx - dragFeedback.plotLeftPx) /
						dragFeedback.plotWidthPx,
					precisionLensWindowMs(
						view.endMs - view.startMs,
						dragFeedback.multiplier,
					) / 2,
				)
			: fineLimitWindow;
	const fineValueFraction =
		fineWindow && dragFeedback
			? windowFraction(dragFeedback.valueMs, fineWindow)
			: null;
	const fineLimitFraction =
		fineLimitWindow && dragFeedback
			? windowFraction(dragFeedback.valueMs, fineLimitWindow)
			: null;
	const rollingStrength =
		dragFeedback?.kind.type === "playhead" && dragFeedback.multiplier > 1
			? rollingEdgeStrength(
					dragFeedback.pointerXPx,
					dragFeedback.plotLeftPx,
					dragFeedback.plotWidthPx,
					ROLLING_EDGE_ZONE_PX,
				)
			: 0;
	const fineSelectionGeometry = fineWindow
		? selectionWindowGeometry(displaySelection, fineWindow)
		: null;
	const otherEdgeMs =
		dragFeedback?.kind.type === "edge"
			? displaySelection[dragFeedback.kind.edge === "start" ? 1 : 0]
			: null;
	const otherEdgeFraction =
		fineWindow && otherEdgeMs !== null
			? windowFraction(otherEdgeMs, fineWindow)
			: null;
	const precisionZone = dragFeedback
		? precisionZoneBounds(
				dragFeedback.startYPx,
				dragFeedback.multiplier,
				globalThis.innerHeight,
			)
		: null;
	// The overlay only draws above ×1, so the ultra threshold is the only
	// boundary it can show: ahead of the pointer at ×10, behind it at ×100.
	const precisionBoundaries = dragFeedback
		? [
				{
					yPx: dragFeedback.startYPx - ULTRA_FINE_DRAG_START_PX,
					label: "Ultra ×100",
				},
			]
		: [];

	const beginDrag = (event: ReactPointerEvent<HTMLElement>, kind: DragKind) => {
		if (event.button !== 0) return;
		event.preventDefault();
		event.stopPropagation();
		const plotBounds = plotRef.current?.getBoundingClientRect();
		const anchorMs =
			kind.type === "band"
				? selection[0]
				: selection[kind.edge === "start" ? 0 : 1];
		const drag: SelectionDragState = {
			kind,
			startX: event.clientX,
			startY: event.clientY,
			plotLeftPx: plotBounds?.left ?? 0,
			plotWidthPx: plotBounds?.width ?? plotWidthPx,
			fine: beginFineDrag(event.clientX, anchorMs),
			origin: selection,
			movementWindow: view,
			moved: false,
			selection,
			valid: true,
		};
		selectionDrag.begin(drag, event.clientX, event.clientY);
		setDragFeedback(selectionDragFeedback(drag, event));
	};

	const onHandleKeyDown = (
		event: ReactKeyboardEvent<HTMLElement>,
		edge: SelectionEdge,
	) => {
		if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
		event.preventDefault();
		event.stopPropagation();
		const distance = event.shiftKey ? KEY_NUDGE_COARSE_MS : KEY_NUDGE_MS;
		onSelectionChange(
			nudgeEdge(
				selection,
				edge,
				event.key === "ArrowRight" ? distance : -distance,
				durationMs,
			),
		);
	};

	const dragHandlers = (kind: DragKind) => ({
		onPointerDown: (event: ReactPointerEvent<HTMLElement>) =>
			beginDrag(event, kind),
	});

	const cancelViewDrag = (event: ReactPointerEvent<HTMLElement>) => {
		if (!engine.ownsViewDrag(event)) return;
		event.stopPropagation();
		engine.endViewDrag();
	};

	const viewDragHandlers = (kind: ViewDragKind) => ({
		onPointerDown: (event: ReactPointerEvent<HTMLElement>) => {
			if (event.button !== 0) return;
			event.preventDefault();
			event.stopPropagation();
			event.currentTarget.setPointerCapture(event.pointerId);
			engine.beginViewDrag(
				kind,
				event,
				event.currentTarget.getBoundingClientRect(),
			);
		},
		onPointerMove: (event: ReactPointerEvent<HTMLElement>) => {
			if (engine.moveViewDrag(event)) event.stopPropagation();
		},
		onPointerUp: (event: ReactPointerEvent<HTMLElement>) => {
			if (engine.finishViewDrag(event)) event.stopPropagation();
		},
		onPointerCancel: cancelViewDrag,
		onLostPointerCapture: cancelViewDrag,
	});

	return {
		plotRef,
		dragFeedback,
		precisionZone,
		precisionBoundaries,
		viewDragHandlers,
		viewDragging,
		view,
		peaks,
		startFraction,
		endFraction,
		stampFraction,
		selectionGeometry,
		valid,
		dragInvalid,
		selectionDrag,
		dragHandlers,
		onHandleKeyDown,
		suggestedEdge,
		displaySelection,
		playheadFraction,
		fineWindow,
		fineLimitWindow,
		rollingStrength,
		fineSelectionGeometry,
		otherEdgeFraction,
		fineValueFraction,
		fineLimitFraction,
		preciseAxis,
		selectionMs,
		canSetStart,
		canSetEnd,
		zoom,
	};
}

export type ClipRangeViewportController = ReturnType<
	typeof useClipRangeViewport
>;
