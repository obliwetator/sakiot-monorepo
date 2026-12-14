// bun test has no Vite to bake VITE_* config into import.meta.env, so mirror
// the required build-time variable here. `??=` keeps a real value when the
// caller (e.g. the deploy engine's env file) already provides one.
process.env.VITE_API_URL ??= "https://sakiot.test/api/";

// The container build uses a same-origin API. Bun has no page location.
if (process.env.VITE_API_URL.startsWith("/") && !globalThis.location) {
	Object.defineProperty(globalThis, "location", {
		value: new URL("https://stage.example.test/dashboard/42"),
		configurable: true,
	});
}
