import type Hls from "hls.js";

/**
 * How far behind the end of a live playlist playback starts or seeks. The
 * newest audio is still being written; at the very end the element stalls
 * until the next 2 s chunk arrives. Matches hls.js's `liveSyncDuration`.
 */
export const LIVE_EDGE_MARGIN_SECONDS = 2;

/**
 * How far a live HLS element's media reaches, in media seconds: the end of
 * its playlist, which hls.js reports as the element's duration and Safari as
 * the end of its seekable range. `null` until the element knows.
 */
export function liveMediaReachSeconds(audio: HTMLMediaElement): number | null {
	if (Number.isFinite(audio.duration)) return audio.duration;
	const { seekable } = audio;
	return seekable.length > 0 ? seekable.end(seekable.length - 1) : null;
}

/** Result of an `attachHlsAudio` attempt. */
export type HlsAttachResult =
	| { kind: "native"; hls: null }
	| { kind: "hls"; hls: Hls }
	| { kind: "direct"; hls: null }
	| { kind: "unsupported"; hls: null }
	| { kind: "inactive"; hls: null };

/**
 * Safari natively decodes HLS and returns "probably" — skip the hls.js
 * download. Some Chromium builds return "maybe" without actually being able
 * to decode HLS, which lands in the native path and immediately fails;
 * require "probably" so those browsers fall through to hls.js.
 */
export function prefersNativeHls(audio: HTMLAudioElement): boolean {
	return audio.canPlayType("application/vnd.apple.mpegurl") === "probably";
}

/**
 * Attaches an HLS playlist to an audio element, choosing between native
 * playback (Safari) and the code-split hls.js loader. Shared by the three
 * playback engines; per-engine behavior is expressed through the options:
 *
 * - `fallbackUrl` — direct media URL used when neither native HLS nor hls.js
 *   can serve the playlist (result `kind: "direct"`).
 * - `onFatal` — invoked for fatal hls.js errors and for the
 *   unsupported/failed-import cases when no fallback URL is given.
 * - `onManifestParsed` — the hls.js start signal, given how far the playlist
 *   reaches (`null` before it lists a segment); the native path relies on
 *   the caller's own `loadedmetadata`/`canplay` listeners.
 * - `unlimitedMaxLatency` — disables hls.js's max-live-latency enforcement
 *   for callers that manage drift themselves (the segmented session);
 *   channel mix keeps hls.js defaults.
 * - `startPositionSeconds` — where hls.js starts loading, kept
 *   `LIVE_EDGE_MARGIN_SECONDS` behind the end of a live playlist, since
 *   hls.js cannot load past it. Live playlists otherwise start at the live
 *   edge.
 * - `isActive` — re-checked after the dynamic import resolves so a cancelled
 *   caller never receives a leaked `Hls` instance.
 *
 * The caller owns the returned instance and must `destroy()` it on cleanup.
 */
export async function attachHlsAudio(options: {
	audio: HTMLAudioElement;
	playlistUrl: string;
	fallbackUrl?: string;
	isActive?: () => boolean;
	onFatal?: (message: string) => void;
	onManifestParsed?: (playlistEndSeconds: number | null) => void;
	unlimitedMaxLatency?: boolean;
	startPositionSeconds?: number;
}): Promise<HlsAttachResult> {
	const { audio, playlistUrl } = options;
	if (prefersNativeHls(audio)) {
		audio.src = playlistUrl;
		return { kind: "native", hls: null };
	}

	let HlsClass: typeof Hls;
	try {
		// Code-split so hls.js never lands in the initial bundle; it is
		// loaded only when an HLS-eligible recording is opened. The light
		// build drops what audio playback never uses (src/vite-env.d.ts).
		({ default: HlsClass } = await import("hls.js/light"));
	} catch (error) {
		options.onFatal?.(`hls.js import failed: ${error}`);
		return { kind: "unsupported", hls: null };
	}
	if (options.isActive?.() === false) {
		return { kind: "inactive", hls: null };
	}
	if (!HlsClass.isSupported()) {
		if (options.fallbackUrl !== undefined) {
			audio.src = options.fallbackUrl;
			return { kind: "direct", hls: null };
		}
		options.onFatal?.("hls not supported in this browser");
		return { kind: "unsupported", hls: null };
	}

	// Staging's web replacement took 12 s. Keep the player alive through
	// transient 5xx responses instead of falling back to a login refresh
	// on the same unavailable server. Preserve hls.js's HTTP status rules.
	const playlist = HlsClass.DefaultConfig.playlistLoadPolicy.default;
	const hls = new HlsClass({
		playlistLoadPolicy: {
			default: {
				...playlist,
				errorRetry: playlist.errorRetry && {
					...playlist.errorRetry,
					maxNumRetry: 5,
				},
			},
		},
		xhrSetup: (request) => {
			request.withCredentials = true;
		},
		liveSyncDuration: LIVE_EDGE_MARGIN_SECONDS,
		...(options.unlimitedMaxLatency
			? { liveMaxLatencyDuration: Number.MAX_SAFE_INTEGER }
			: {}),
		// The start position depends on the playlist, so loading waits for it.
		...(options.startPositionSeconds !== undefined
			? { autoStartLoad: false }
			: {}),
	});
	const requestedStart = options.startPositionSeconds;
	hls.on(HlsClass.Events.MANIFEST_PARSED, (_event, data) => {
		const details = data.levels[0]?.details;
		if (requestedStart !== undefined) {
			hls.startLoad(
				details?.live
					? Math.min(
							requestedStart,
							Math.max(0, details.edge - LIVE_EDGE_MARGIN_SECONDS),
						)
					: requestedStart,
			);
		}
		options.onManifestParsed?.(details?.fragments.length ? details.edge : null);
	});
	hls.on(HlsClass.Events.ERROR, (_event, data) => {
		if (data.fatal) {
			options.onFatal?.(`hls fatal: ${data.type}/${data.details}`);
		}
	});
	hls.loadSource(playlistUrl);
	hls.attachMedia(audio);
	return { kind: "hls", hls };
}
