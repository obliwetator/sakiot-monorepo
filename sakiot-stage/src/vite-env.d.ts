/// <reference types="vite/client" />

declare const __BUNDLE_VERSION__: string;

// hls.js ships no declarations for its light build, which is the full build
// without the parts audio playback never uses (alternate audio, subtitles,
// DRM, CMCD, content steering, interstitials). The API is the same.
declare module "hls.js/light" {
	export { default } from "hls.js";
}
