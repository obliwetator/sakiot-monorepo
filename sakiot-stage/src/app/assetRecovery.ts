// The page can outlive the retention period of its lazy chunks and audio DSP.
export async function fetchBundleVersion(): Promise<string | null> {
	const response = await fetch(`/version.json?t=${Date.now()}`, {
		cache: "no-store",
		headers: { Accept: "application/json" },
	});
	if (!response.ok) return null;
	const data: unknown = await response.json();
	return data &&
		typeof data === "object" &&
		"version" in data &&
		typeof data.version === "string" &&
		data.version.trim()
		? data.version
		: null;
}

const listeners = new Set<() => void>();
const blockers = new Set<symbol>();
let failed = false;

export function subscribeAssets(listener: () => void) {
	listeners.add(listener);
	return () => {
		listeners.delete(listener);
	};
}
function notify() {
	for (const listener of listeners) listener();
}
export const assetUnavailable = () => failed;
export const reloadBlocked = () => blockers.size > 0;

export function protectDraft() {
	const id = Symbol();
	blockers.add(id);
	notify();
	return () => {
		blockers.delete(id);
		notify();
	};
}

// Check on both sides of the request. Navigation can unmount the editor in
// between, and editing can also begin while version.json is in flight.
export async function canRecover(
	current: string,
	readVersion: () => Promise<string | null>,
	storage: () => Pick<Storage, "getItem" | "setItem">,
) {
	if (reloadBlocked()) return false;
	try {
		const latest = await readVersion();
		if (!latest || latest === current || reloadBlocked()) return false;
		const key = `sakiot.reloaded.${latest}`;
		const session = storage();
		if (session.getItem(key)) return false;
		session.setItem(key, "1");
		return session.getItem(key) === "1";
	} catch {
		return false;
	}
}

export function reportAssetFailure() {
	if (typeof window === "undefined" || failed) return;
	failed = true;
	notify();
	void canRecover(
		__BUNDLE_VERSION__,
		fetchBundleVersion,
		() => window.sessionStorage,
	).then((safe) => {
		if (safe && !reloadBlocked()) window.location.reload();
	});
}
