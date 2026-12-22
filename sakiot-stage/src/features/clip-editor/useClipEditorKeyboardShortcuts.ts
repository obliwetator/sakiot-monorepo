import { useEffect, useEffectEvent } from "react";
import { listenForPlaybackShortcuts } from "../audio-dashboard/playbackShortcuts";
import { isEffectSettingsJsonShortcut } from "./effectSettingsJson";
import { isInspectorFeatureDisabled } from "./inspectorFeaturePolicy";
import type { UseClipEditorReturn } from "./useClipEditor";

export function useClipEditorKeyboardShortcuts(
	editor: UseClipEditorReturn,
	openEffectSettingsJson: () => void,
	openOptions: () => void,
) {
	// Works in text fields too, as the effect settings are edited in one.
	const onJsonShortcut = useEffectEvent((event: KeyboardEvent) => {
		if (!isEffectSettingsJsonShortcut(event)) return;
		event.preventDefault();
		openEffectSettingsJson();
	});
	useEffect(() => {
		const listener = (event: KeyboardEvent) => onJsonShortcut(event);
		window.addEventListener("keydown", listener);
		return () => window.removeEventListener("keydown", listener);
	}, []);

	const onShortcut = useEffectEvent((event: KeyboardEvent): boolean => {
		if (isEffectSettingsJsonShortcut(event)) return false;
		const modifier = event.ctrlKey || event.metaKey;
		const key = event.key.toLowerCase();
		if (modifier && key === "z") {
			if (event.shiftKey) editor.redo();
			else editor.undo();
			return true;
		}
		if (modifier && key === "y") {
			editor.redo();
			return true;
		}
		if (modifier && key === "c") {
			if (!editor.selectedSegment) return false;
			editor.copy();
			return true;
		}
		if (modifier && key === "x") {
			if (!editor.selectedSegment) return false;
			editor.cut();
			return true;
		}
		if (modifier && key === "v") {
			editor.paste();
			return true;
		}
		if (modifier && key === "a") {
			editor.selectMany(editor.edit.segments.map((segment) => segment.id));
			return true;
		}
		if (modifier && event.key === ",") {
			openOptions();
			return true;
		}
		if (modifier) return false;
		if (event.key === "Escape") {
			if (editor.selectedSegments.length === 0) return false;
			editor.select(null);
			return true;
		}
		if (event.key === " " || event.code === "Space") {
			if (!event.repeat) editor.togglePlay();
			return true;
		}
		const segment = editor.selectedSegment;
		const selected = editor.selectedSegments.length;
		if (event.key === "Delete" || event.key === "Backspace") {
			if (!segment || isInspectorFeatureDisabled("delete", selected)) {
				return false;
			}
			editor.removeSelected();
			return true;
		}
		if (segment && key === "s") {
			if (isInspectorFeatureDisabled("split", selected)) return false;
			editor.splitSelectedAtPlayhead();
			return true;
		}
		if (segment && key === "r") {
			if (isInspectorFeatureDisabled("reverse", selected)) return false;
			editor.toggleReverse();
			return true;
		}
		if (segment && key === "m") {
			editor.mergeSelected();
			return true;
		}
		if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return false;
		const distance = event.shiftKey ? 1 : 0.1;
		editor.setPosition(
			Math.max(
				0,
				editor.positionSec +
					(event.key === "ArrowRight" ? distance : -distance),
			),
		);
		return true;
	});
	useEffect(() => listenForPlaybackShortcuts((event) => onShortcut(event)), []);
}
