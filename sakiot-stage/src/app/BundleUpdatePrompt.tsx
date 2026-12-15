import {
	useCallback,
	useEffect,
	useRef,
	useState,
	useSyncExternalStore,
} from "react";
import { useRealtimeStatus } from "../realtime/status";
import { Button, Notice } from "../shared/ui";

import {
	assetUnavailable,
	fetchBundleVersion,
	reloadBlocked,
	subscribeAssets,
} from "./assetRecovery";

const CURRENT_BUNDLE_VERSION = __BUNDLE_VERSION__;
const VERSION_CHECK_INTERVAL_MS = 5 * 60 * 1000;

function useBundleUpdateAvailable() {
	const currentBundleVersionRef = useRef(CURRENT_BUNDLE_VERSION);
	const [updateAvailable, setUpdateAvailable] = useState(false);

	const checkVersion = useCallback(async () => {
		if (import.meta.env.DEV) return;

		try {
			const version = await fetchBundleVersion();
			if (version === null || updateAvailable) return;

			if (currentBundleVersionRef.current !== version) {
				setUpdateAvailable(true);
			}
		} catch {
			// Ignore transient network errors. The next poll will retry.
		}
	}, [updateAvailable]);

	useEffect(() => {
		void checkVersion();

		const intervalId = window.setInterval(() => {
			void checkVersion();
		}, VERSION_CHECK_INTERVAL_MS);

		const handleVisibilityChange = () => {
			if (document.visibilityState === "visible") {
				void checkVersion();
			}
		};

		window.addEventListener("focus", checkVersion);
		document.addEventListener("visibilitychange", handleVisibilityChange);

		return () => {
			window.clearInterval(intervalId);
			window.removeEventListener("focus", checkVersion);
			document.removeEventListener("visibilitychange", handleVisibilityChange);
		};
	}, [checkVersion]);

	return updateAvailable;
}

export function BundleUpdatePrompt() {
	// The realtime server speaking a newer protocol (close 4400) also means
	// this bundle is out of date.
	const bundleUpdated = useBundleUpdateAvailable();
	const realtimeStatus = useRealtimeStatus();
	const failed = useSyncExternalStore(subscribeAssets, assetUnavailable);
	const blocked = useSyncExternalStore(subscribeAssets, reloadBlocked);
	const updateAvailable =
		failed || bundleUpdated || realtimeStatus === "unsupported";

	return (
		updateAvailable && (
			<div className="fixed bottom-4 left-1/2 z-[60] -translate-x-1/2">
				<Notice className="items-center" tone={"info"} announce="status">
					{failed ? "Some files are unavailable" : "New version available"}
					{blocked ? (
						" Save or download your draft before reloading."
					) : (
						<Button
							variant="primary"
							size="sm"
							onPress={() => window.location.reload()}
						>
							Reload
						</Button>
					)}
				</Notice>
			</div>
		)
	);
}
