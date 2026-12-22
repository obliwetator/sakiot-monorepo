import { type RefObject, useEffect, useSyncExternalStore } from "react";
import type { SessionDeepLink } from "./logicalSessionPlaybackState";
import type { SelectionManifest } from "./logicalSessionSelection";
import { listenForPlaybackShortcuts } from "./playbackShortcuts";
import type { SessionSelectionEngine } from "./sessionSelectionEngine";
import type { SegmentedSessionPlayback } from "./useSegmentedSessionPlayback";
import type { SilenceFreePlayback } from "./useSilenceFreePlayback";

const HINT_MS = 4_000;

/**
 * React adapter for {@link SessionSelectionEngine}. The caller creates the
 * engine, because the players report to it and it drives the players.
 */
export function useSessionSelectionController(options: {
	engine: SessionSelectionEngine;
	sessionId: string;
	manifest: SelectionManifest | null;
	deepLink: SessionDeepLink | null;
	normal: SegmentedSessionPlayback;
	silence: SilenceFreePlayback;
	clipEditorRef: RefObject<HTMLDivElement | null>;
}) {
	const { clipEditorRef, engine, normal, silence } = options;
	const snapshot = useSyncExternalStore(engine.subscribe, engine.getSnapshot);
	const { loopSelection, playbackTab, selection, selectionHint } = snapshot;
	const active = playbackTab === "silence" ? silence : normal;

	useEffect(() => {
		engine.setPlayers({ normal: normal.engine, silence: silence.engine });
	}, [engine, normal.engine, silence.engine]);
	useEffect(() => {
		const draftedFromStamp = engine.setSession({
			sessionId: options.sessionId,
			manifest: options.manifest,
			silenceDurationMs: silence.durationMs,
			deepLink: options.deepLink,
		});
		if (!draftedFromStamp) return;
		requestAnimationFrame(() => {
			clipEditorRef.current?.scrollIntoView({
				behavior: "smooth",
				block: "center",
			});
		});
	}, [
		clipEditorRef,
		engine,
		options.deepLink,
		options.manifest,
		options.sessionId,
		silence.durationMs,
	]);
	// `active` changes with every reported position, so a preview or loop also
	// ends when a seek takes the playhead out of the selection.
	useEffect(() => {
		active.syncBound(selection, loopSelection);
	}, [active, loopSelection, selection]);
	useEffect(() => {
		if (!selectionHint) return;
		const timeout = globalThis.setTimeout(engine.clearHint, HINT_MS);
		return () => globalThis.clearTimeout(timeout);
	}, [engine, selectionHint]);
	useEffect(() => listenForPlaybackShortcuts(engine.handleShortcut), [engine]);

	return { ...snapshot, previewing: active.boundActive };
}
