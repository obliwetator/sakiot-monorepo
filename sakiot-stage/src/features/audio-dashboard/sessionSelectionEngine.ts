import {
	applyEdge,
	canSetSelectionEdge,
	nearestSelectionEdge,
	type SelectionEdge,
} from "./clipSelection";
import { isResetClipSelectionShortcut } from "./clipSelectionShortcuts";
import type { SessionDeepLink } from "./logicalSessionPlaybackState";
import {
	reconcileSessionSelection,
	resetClipSelection,
	type SelectionManifest,
	type SessionSelection,
	selectionAroundStamp,
} from "./logicalSessionSelection";
import type { PlaybackShortcutTarget } from "./playbackShortcuts";
import { PlaybackStore } from "./playbackStore";

const ARROW_SEEK_MS = 5_000;
const CTRL_ARROW_SEEK_MS = 30_000;
const CLIP_ARROW_SEEK_MS = 100;
const CLIP_SHIFT_ARROW_SEEK_MS = 1_000;
const CLIP_CTRL_ARROW_SEEK_MS = 5_000;

export type SessionTab = "normal" | "silence";

/** What the selection drives in each tab's playback engine. */
export interface SelectionPlayer {
	getSnapshot(): { readonly positionMs: number };
	setSeekPreviewMs(positionMs: number | null): void;
	startAt(positionMs: number, autoplay: boolean): void;
	seek(positionMs: number, selection: SessionSelection, loop: boolean): void;
	togglePlay(selection: SessionSelection, loop: boolean): void;
	togglePreview(selection: SessionSelection, loop: boolean): void;
	updateLoop(enabled: boolean, selection: SessionSelection): void;
	clearBound(): void;
	stop(): void;
}

/** The silence-free media knows its own duration; the manifest does not. */
interface SilencePlayer extends SelectionPlayer {
	getSnapshot(): { readonly positionMs: number; readonly durationMs: number };
}

export interface SelectionPlayers {
	normal: SelectionPlayer;
	silence: SilencePlayer;
}

export interface SelectionSession {
	sessionId: string;
	/** Null while the manifest loads. */
	manifest: SelectionManifest | null;
	/** Zero until the silence-free media reports its duration. */
	silenceDurationMs: number;
	deepLink: SessionDeepLink | null;
}

export interface SessionSelectionSnapshot {
	/** The clip range of the visible tab. */
	readonly selection: SessionSelection;
	readonly playbackTab: SessionTab;
	readonly loopSelection: boolean;
	readonly selectionHint: string | null;
}

type KeyPress = Pick<
	KeyboardEvent,
	"key" | "code" | "repeat" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey"
>;

/**
 * The clip range of a recording session, kept apart for its normal and
 * silence-free timelines, and the shortcuts that act on whichever of the two
 * is visible. It drives the players but owns none of their state: positions
 * are read from the engines when they are needed.
 */
export class SessionSelectionEngine extends PlaybackStore<SessionSelectionSnapshot> {
	private players: SelectionPlayers | null = null;
	private readonly selections: {
		normal: SessionSelection;
		/** Null until the silence-free timeline has a duration. */
		silence: SessionSelection | null;
	} = { normal: [0, 0], silence: null };
	private session: SelectionSession | null = null;
	/** The last manifest seen; it outlives a reload to detect a new session. */
	private manifest: SelectionManifest | null = null;
	private silenceDurationMs = 0;
	private appliedDeepLink: string | null = null;
	/** The player used last, which the playback shortcuts keep driving. */
	private lastPlayback: PlaybackShortcutTarget | null = null;

	constructor() {
		super({
			selection: [0, 0],
			playbackTab: "normal",
			loopSelection: false,
			selectionHint: null,
		});
	}

	setPlayers(players: SelectionPlayers): void {
		this.players = players;
	}

	/**
	 * Fits both ranges to the session's current durations and follows its deep
	 * link once. True when that link just drafted a clip around a stamp.
	 */
	setSession(session: SelectionSession): boolean {
		this.session = session;
		if (session.manifest) this.fitNormalSelection(session.manifest);
		if (session.silenceDurationMs > 0) {
			this.fitSilenceSelection(session.silenceDurationMs);
		}
		return this.followDeepLink(session);
	}

	readonly changeSelection = (next: SessionSelection): void => {
		this.clearHint();
		this.store(this.snapshot.playbackTab, next);
	};

	readonly resetSelection = (): void => {
		const { playbackTab } = this.snapshot;
		const deepLink = this.session?.deepLink;
		this.activePlayer?.clearBound();
		this.clearHint();
		this.store(
			playbackTab,
			resetClipSelection(
				this.activeDurationMs,
				playbackTab === "normal" && deepLink?.fromStamp
					? deepLink.positionMs
					: undefined,
			),
		);
	};

	readonly setSelectionEdgeFromPlayhead = (edge: SelectionEdge): void => {
		const { playbackTab, selection } = this.snapshot;
		const positionMs = this.activePositionMs;
		if (!canSetSelectionEdge(selection, edge, positionMs)) {
			this.publish({
				selectionHint:
					edge === "start"
						? "The playhead is at or beyond the right edge. Use O or E for that side."
						: "The playhead is at or before the left edge. Use I or E for that side.",
			});
			return;
		}
		this.activePlayer?.setSeekPreviewMs(null);
		this.clearHint();
		this.store(
			playbackTab,
			applyEdge(selection, edge, positionMs, this.activeDurationMs),
		);
	};

	readonly setNearestEdgeFromPlayhead = (): void => {
		this.setSelectionEdgeFromPlayhead(
			nearestSelectionEdge(this.snapshot.selection, this.activePositionMs),
		);
	};

	readonly clearHint = (): void => {
		this.publish({ selectionHint: null });
	};

	readonly seekActive = (positionMs: number): void => {
		const { loopSelection, playbackTab, selection } = this.snapshot;
		this.clearHint();
		this.rememberActivePlayback(playbackTab);
		this.activePlayer?.seek(positionMs, selection, loopSelection);
	};

	readonly toggleActivePreview = (): void => {
		const { loopSelection, selection } = this.snapshot;
		this.activePlayer?.togglePreview(selection, loopSelection);
	};

	readonly changeLoopSelection = (enabled: boolean): void => {
		const { selection } = this.snapshot;
		if (enabled && selection[1] <= selection[0]) return;
		this.publish({ loopSelection: enabled });
		this.activePlayer?.updateLoop(enabled, selection);
	};

	readonly disableLoop = (): void => {
		this.publish({ loopSelection: false });
	};

	readonly selectPlaybackTab = (tab: SessionTab): void => {
		const { playbackTab } = this.snapshot;
		if (tab === playbackTab) return;
		this.clearHint();
		this.disableLoop();
		this.activePlayer?.stop();
		// The remembered shortcut target belonged to the player that is now
		// hidden, so Space and the arrow keys would keep driving a paused,
		// invisible player. Forget it; the shortcuts fall back to the
		// newly visible tab's player.
		this.lastPlayback = null;
		if (tab === "silence") {
			this.selections.silence ??= resetClipSelection(
				this.players?.silence.getSnapshot().durationMs ?? 0,
			);
		}
		this.publish({
			playbackTab: tab,
			selection: this.selections[tab] ?? [0, 0],
		});
	};

	readonly rememberPlayback = (target: PlaybackShortcutTarget): void => {
		this.lastPlayback = target;
	};

	/** Forgets a player that is going away, unless another was used since. */
	readonly forgetPlayback = (targetId: string): void => {
		if (this.lastPlayback?.id === targetId) this.lastPlayback = null;
	};

	readonly rememberActivePlayback = (tab: SessionTab): void => {
		this.rememberPlayback({
			id: `${this.session?.sessionId}:${tab}`,
			toggle: () =>
				this.players?.[tab].togglePlay(
					this.snapshot.selection,
					this.snapshot.loopSelection,
				),
			seek: (positionMs) =>
				this.players?.[tab].seek(
					positionMs,
					this.snapshot.selection,
					this.snapshot.loopSelection,
				),
			position: () => this.players?.[tab].getSnapshot().positionMs ?? 0,
		});
	};

	/** Acts on a key press; true when it was one of the session's shortcuts. */
	readonly handleShortcut = (event: KeyPress): boolean => {
		if (isResetClipSelectionShortcut(event)) {
			this.resetSelection();
			return true;
		}
		if (event.key === " " || event.code === "Space") {
			if (!event.repeat) this.toggleLastPlayback();
			return true;
		}
		if (event.key === "i" || event.key === "I") {
			this.setSelectionEdgeFromPlayhead("start");
			return true;
		}
		if (event.key === "o" || event.key === "O") {
			this.setSelectionEdgeFromPlayhead("end");
			return true;
		}
		if (event.key === "e" || event.key === "E") {
			if (!event.repeat) this.setNearestEdgeFromPlayhead();
			return true;
		}
		if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return false;
		if (event.altKey) return false;
		const distanceMs =
			this.arrowSeekMs(event) * (event.key === "ArrowRight" ? 1 : -1);
		const remembered = this.lastPlayback;
		if (remembered) remembered.seek(remembered.position() + distanceMs);
		else this.seekActive(this.activePositionMs + distanceMs);
		return true;
	};

	private get activePlayer(): SelectionPlayer | undefined {
		return this.players?.[this.snapshot.playbackTab];
	}

	private get activePositionMs(): number {
		return this.activePlayer?.getSnapshot().positionMs ?? 0;
	}

	private get activeDurationMs(): number {
		return this.snapshot.playbackTab === "silence"
			? (this.players?.silence.getSnapshot().durationMs ?? 0)
			: (this.session?.manifest?.durationMs ?? 0);
	}

	private toggleLastPlayback(): void {
		if (!this.lastPlayback) {
			this.rememberActivePlayback(this.snapshot.playbackTab);
		}
		this.lastPlayback?.toggle();
	}

	/** Arrows move finely while a clip drafted from a stamp is being trimmed. */
	private arrowSeekMs(event: KeyPress): number {
		const coarse = event.ctrlKey || event.metaKey;
		const trimmingStampDraft =
			!this.lastPlayback &&
			this.snapshot.playbackTab === "normal" &&
			this.session?.deepLink?.fromStamp;
		if (!trimmingStampDraft) return coarse ? CTRL_ARROW_SEEK_MS : ARROW_SEEK_MS;
		if (coarse) return CLIP_CTRL_ARROW_SEEK_MS;
		return event.shiftKey ? CLIP_SHIFT_ARROW_SEEK_MS : CLIP_ARROW_SEEK_MS;
	}

	private store(tab: SessionTab, next: SessionSelection): void {
		const current = this.selections[tab];
		const selection =
			current && current[0] === next[0] && current[1] === next[1]
				? current
				: next;
		this.selections[tab] = selection;
		if (tab === this.snapshot.playbackTab) this.publish({ selection });
	}

	private fitNormalSelection(manifest: SelectionManifest): void {
		const previous = this.manifest;
		if (
			previous?.recordingSessionId === manifest.recordingSessionId &&
			previous.durationMs === manifest.durationMs
		) {
			return;
		}
		this.manifest = manifest;
		this.store(
			"normal",
			reconcileSessionSelection(this.selections.normal, previous, manifest),
		);
	}

	private fitSilenceSelection(durationMs: number): void {
		const previousMs = this.silenceDurationMs;
		if (previousMs === durationMs) return;
		this.silenceDurationMs = durationMs;
		const timeline = (ms: number) => ({
			recordingSessionId: "silence-free",
			durationMs: ms,
		});
		this.store(
			"silence",
			reconcileSessionSelection(
				this.selections.silence ?? [0, 0],
				this.selections.silence && previousMs > 0 ? timeline(previousMs) : null,
				timeline(durationMs),
			),
		);
	}

	private followDeepLink(session: SelectionSession): boolean {
		const { deepLink, manifest, sessionId, silenceDurationMs } = session;
		if (!deepLink || !this.players) return false;
		const { fromStamp, positionMs, silenceFree } = deepLink;
		const key = `${sessionId}:${positionMs}:${silenceFree ? "silence-free" : fromStamp}`;
		if (this.appliedDeepLink === key) return false;
		if (silenceFree) {
			if (silenceDurationMs <= 0) return false;
			this.appliedDeepLink = key;
			this.players.silence.startAt(
				Math.min(positionMs, silenceDurationMs),
				false,
			);
			return false;
		}
		if (!manifest) return false;
		this.appliedDeepLink = key;
		const startMs = Math.min(positionMs, manifest.durationMs);
		this.players.normal.clearBound();
		this.disableLoop();
		this.players.normal.startAt(startMs, false);
		if (!fromStamp) return false;
		this.store("normal", selectionAroundStamp(startMs, manifest.durationMs));
		return true;
	}
}
