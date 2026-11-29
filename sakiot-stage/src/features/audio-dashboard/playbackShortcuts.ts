function targetElement(target: EventTarget | null): HTMLElement | null {
	return target instanceof HTMLElement ? target : null;
}

export interface PlaybackShortcutTarget {
	id: string;
	toggle: () => void;
	seek: (positionMs: number) => void;
	position: () => number;
}

/** Text-entry controls retain ordinary typing instead of triggering playback. */
export function playbackShortcutTargetAcceptsText(
	target: EventTarget | null,
): boolean {
	const element = targetElement(target);
	if (!element) return false;
	return Boolean(
		element.closest(
			'input:not([type="range"]):not([type="button"]):not([type="checkbox"]):not([type="radio"]):not([type="reset"]):not([type="submit"]), textarea, select, [contenteditable]:not([contenteditable="false"])',
		),
	);
}

/** Open dialogs, menus and pick lists, which own every key while focused. */
const OVERLAY =
	'[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]';
/** Controls that act on Space. */
const PRESSES_ON_SPACE =
	'button, a[href], summary, input[type="checkbox"], input[type="radio"], input[type="button"], input[type="submit"], input[type="reset"], [role="button"], [role="link"], [role="checkbox"], [role="switch"], [role="radio"], [role="tab"], [role="row"], [role="treeitem"], [role="gridcell"]';
/** Controls that move on the left and right arrows. */
const MOVES_ON_ARROWS =
	'input[type="range"], [role="slider"], [role="scrollbar"], [role="spinbutton"], [role="tab"], [role="tablist"], [role="radio"], [role="radiogroup"], [role="toolbar"], [role="tree"], [role="treegrid"], [role="grid"], [role="combobox"]';
/** Widgets that jump to an item by its first letters. */
const TYPES_AHEAD = '[role="tree"], [role="treegrid"], [role="grid"]';

/** The focused element, and whether the keyboard brought focus to it. */
let focusOrigin: { element: EventTarget | null; fromKeyboard: boolean } | null =
	null;
let trackingFocusOrigin = false;

/**
 * Remembers, as each element gets focus, whether the browser gave it the
 * keyboard focus ring (`:focus-visible`): Tab does, a click does not, and
 * neither does script focus after a click. It has to be read then: once any
 * key is pressed, the focused element matches the pseudo-class regardless.
 */
function trackFocusOrigin(): void {
	if (trackingFocusOrigin) return;
	trackingFocusOrigin = true;
	document.addEventListener(
		"focusin",
		(event) => {
			focusOrigin = {
				element: event.target,
				fromKeyboard:
					event.target instanceof Element &&
					event.target.matches(":focus-visible"),
			};
		},
		true,
	);
}

function isSpace(event: KeyboardEvent): boolean {
	return event.key === " " || event.code === "Space";
}

/**
 * Whether a key press belongs to the focused element rather than to the
 * playback shortcuts: typing in a text field, anything in an open dialog,
 * menu or pick list, and a control's own keys (Space presses, the arrows
 * move, letters jump through a tree) when the keyboard brought focus to it,
 * as someone who navigates with Tab needs. A control that was clicked keeps
 * none of them, so the shortcuts keep working wherever the pointer was last.
 */
export function keyBelongsToFocusedElement(event: KeyboardEvent): boolean {
	const element = targetElement(event.target);
	if (!element) return false;
	if (playbackShortcutTargetAcceptsText(element) || element.closest(OVERLAY)) {
		return true;
	}
	if (focusOrigin?.element !== element || !focusOrigin.fromKeyboard) {
		return false;
	}
	if (isSpace(event)) return Boolean(element.closest(PRESSES_ON_SPACE));
	if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
		return Boolean(element.closest(MOVES_ON_ARROWS));
	}
	return event.key.length === 1 && Boolean(element.closest(TYPES_AHEAD));
}

/**
 * Listens for playback shortcuts across the page, ahead of the focused
 * element: React Aria's controls stop the keys they handle (Space on a
 * button or tab, the arrows on a tab list or slider), so a control clicked
 * last used to keep them. `handler` returns whether it used the key; a used
 * key goes no further, so the focused control does not act on it as well.
 */
export function listenForPlaybackShortcuts(
	handler: (event: KeyboardEvent) => boolean,
): () => void {
	trackFocusOrigin();
	let spaceUsed = false;
	const onKeyDown = (event: KeyboardEvent) => {
		if (keyBelongsToFocusedElement(event) || !handler(event)) return;
		event.preventDefault();
		event.stopPropagation();
		if (isSpace(event)) spaceUsed = true;
	};
	// Buttons and checkboxes act on Space once it is released.
	const onKeyUp = (event: KeyboardEvent) => {
		if (!spaceUsed || !isSpace(event)) return;
		spaceUsed = false;
		event.preventDefault();
		event.stopPropagation();
	};
	window.addEventListener("keydown", onKeyDown, true);
	window.addEventListener("keyup", onKeyUp, true);
	return () => {
		window.removeEventListener("keydown", onKeyDown, true);
		window.removeEventListener("keyup", onKeyUp, true);
	};
}
