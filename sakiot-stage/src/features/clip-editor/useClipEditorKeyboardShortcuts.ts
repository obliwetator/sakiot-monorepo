import { useEffect, useRef } from "react";
import { listenForPlaybackShortcuts } from "../audio-dashboard/playbackShortcuts";
import { isEffectSettingsJsonShortcut } from "./effectSettingsJson";
import { isInspectorFeatureDisabled } from "./inspectorFeaturePolicy";
import type { UseClipEditorReturn } from "./useClipEditor";

export function useClipEditorKeyboardShortcuts(
	editor: UseClipEditorReturn,
	openEffectSettingsJson: () => void,
	openOptions: () => void,
) {
	const editorRef = useRef(editor);
	const openEffectSettingsJsonRef = useRef(openEffectSettingsJson);
	const openOptionsRef = useRef(openOptions);
	useEffect(() => {
		editorRef.current = editor;
		openEffectSettingsJsonRef.current = openEffectSettingsJson;
		openOptionsRef.current = openOptions;
	}, [editor, openEffectSettingsJson, openOptions]);

	// Works in text fields too, as the effect settings are edited in one.
	useEffect(() => {
		const handleJsonShortcut = (event: KeyboardEvent) => {
			if (!isEffectSettingsJsonShortcut(event)) return;
			event.preventDefault();
			openEffectSettingsJsonRef.current();
		};
		window.addEventListener("keydown", handleJsonShortcut);
		return () => window.removeEventListener("keydown", handleJsonShortcut);
	}, []);

	useEffect(() => {
		const handleShortcut = (event: KeyboardEvent): boolean => {
			if (isEffectSettingsJsonShortcut(event)) return false;
			const current = editorRef.current;
			const modifier = event.ctrlKey || event.metaKey;
			const key = event.key.toLowerCase();
			if (modifier && key === "z") {
				if (event.shiftKey) current.redo();
				else current.undo();
				return true;
			}
			if (modifier && key === "y") {
				current.redo();
				return true;
			}
			if (modifier && key === "c") {
				if (!current.selectedSegment) return false;
				current.copy();
				return true;
			}
			if (modifier && key === "x") {
				if (!current.selectedSegment) return false;
				current.cut();
				return true;
			}
			if (modifier && key === "v") {
				current.paste();
				return true;
			}
			if (modifier && key === "a") {
				current.selectMany(current.edit.segments.map((segment) => segment.id));
				return true;
			}
			if (modifier && event.key === ",") {
				openOptionsRef.current();
				return true;
			}
			if (modifier) return false;
			if (event.key === "Escape") {
				if (current.selectedSegments.length === 0) return false;
				current.select(null);
				return true;
			}
			if (event.key === " " || event.code === "Space") {
				if (!event.repeat) current.togglePlay();
				return true;
			}
			const segment = current.selectedSegment;
			const selected = current.selectedSegments.length;
			if (event.key === "Delete" || event.key === "Backspace") {
				if (!segment || isInspectorFeatureDisabled("delete", selected)) {
					return false;
				}
				current.removeSelected();
				return true;
			}
			if (segment && key === "s") {
				if (isInspectorFeatureDisabled("split", selected)) return false;
				current.splitSelectedAtPlayhead();
				return true;
			}
			if (segment && key === "r") {
				if (isInspectorFeatureDisabled("reverse", selected)) return false;
				current.toggleReverse();
				return true;
			}
			if (segment && key === "m") {
				current.mergeSelected();
				return true;
			}
			if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return false;
			const distance = event.shiftKey ? 1 : 0.1;
			current.setPosition(
				Math.max(
					0,
					current.positionSec +
						(event.key === "ArrowRight" ? distance : -distance),
				),
			);
			return true;
		};
		return listenForPlaybackShortcuts(handleShortcut);
	}, []);
}
