import { test as base, expect, type Page, type Route } from "@playwright/test";

interface ConsoleAudit {
	/** Allow only a deliberately exercised browser diagnostic in this test. */
	allow: (pattern: RegExp) => void;
}

export { expect };

/** Every guild-wide capability, as the guild list reports an owner's. */
export const OWNER_CAPABILITIES = [
	"manage_settings",
	"manage_permissions",
	"preview_roles",
	"delete_recordings",
	"moderate_clips",
];

/**
 * Redux Toolkit's development checks warn when they take more than 32 ms. On a
 * loaded CI runner that measures the machine, not the app, so no test fails on
 * it; developers still see it in the browser.
 */
const MACHINE_SPEED_WARNINGS = [
	/(?:Immutable|Serializable)StateInvariantMiddleware took \d+ms/,
];

export const test = base.extend<{
	consoleAudit: ConsoleAudit;
	pageFrameAudit: undefined;
	realtimeSocket: undefined;
}>({
	// The page never scrolls, so anything taller than the frame under the navbar
	// is clipped and out of reach, and anything that escapes it stretches the
	// document, where focus can scroll the whole app with no way back. Pages
	// scroll in their own windows instead.
	pageFrameAudit: [
		async ({ page }, use) => {
			await use(undefined);
			const overflow = await page
				.evaluate(() => {
					const frame = document.querySelector("[data-testid=page-frame]");
					const root = document.documentElement;
					return {
						frame: frame ? frame.scrollHeight - frame.clientHeight : 0,
						document: root.scrollHeight - root.clientHeight,
					};
				})
				.catch(() => ({ frame: 0, document: 0 })); // The page closed or left.
			expect(overflow.frame, "Taller than the page frame").toBeLessThan(2);
			expect(overflow.document, "Escaped into the document").toBeLessThan(2);
		},
		{ auto: true },
	],
	// Every logged-in page opens the realtime socket. Unless a test plays the
	// server side itself (its own `page.routeWebSocket` takes precedence),
	// the socket opens but the server never sends `ready`: realtime stays
	// `connecting` and pages keep polling.
	realtimeSocket: [
		async ({ page }, use) => {
			await page.routeWebSocket(/\/api\/realtime$/, () => {
				// Silent server.
			});
			await use(undefined);
		},
		{ auto: true },
	],
	consoleAudit: [
		async ({ page }, use) => {
			const diagnostics: string[] = [];
			const allowed: RegExp[] = [...MACHINE_SPEED_WARNINGS];
			page.on("console", (message) => {
				if (message.type() === "warning" || message.type() === "error") {
					const url = message.location().url;
					diagnostics.push(
						`[${message.type()}] ${message.text()}${url ? ` @ ${url}` : ""}`,
					);
				}
			});
			page.on("pageerror", (error) => {
				diagnostics.push(`[pageerror] ${error.message}`);
			});
			await use({ allow: (pattern) => allowed.push(pattern) });
			expect(
				diagnostics.filter(
					(message) => !allowed.some((pattern) => pattern.test(message)),
				),
				"Unexpected browser console warning/error",
			).toEqual([]);
		},
		{ auto: true },
	],
});

const RECORDING_OPT_OUT_PATH =
	/\/api\/users\/current\/guilds\/[^/]+\/recording-opt-out$/;
const RECORDING_PRIVACY_PATH =
	/\/api\/users\/current\/guilds\/[^/]+\/recording-privacy$/;
const BOT_LOG_PATH = /^\/api\/admin\/guilds\/[^/]+\/bot-log$/;
const VOICE_PRESENCE_PATH = /\/api\/current\/[^/]+\/voice-presence$/;

/**
 * Answers the endpoints every page queries on its own, so catch-all API mocks
 * can try it before their own routes (it returns false for anything else):
 *
 * - the recording opt-out and listening consent the account menu shows for
 *   the selected server, as a member who is recorded, shares their
 *   recordings, and whose changes are accepted;
 * - voice presence for the recordings sidebar, with nobody in voice.
 */
export async function fulfillSharedRoutes(
	route: Route,
	headers: Record<string, string>,
): Promise<boolean> {
	const request = route.request();
	const path = new URL(request.url()).pathname;
	const json = { ...headers, "Content-Type": "application/json" };
	if (VOICE_PRESENCE_PATH.test(path)) {
		await route.fulfill({
			status: 200,
			headers: json,
			body: JSON.stringify({ available: true, channels: [] }),
		});
		return true;
	}
	if (BOT_LOG_PATH.test(path)) {
		await route.fulfill({ status: 200, headers: json, body: "[]" });
		return true;
	}
	const initial = RECORDING_OPT_OUT_PATH.test(path)
		? { opted_out: false }
		: RECORDING_PRIVACY_PATH.test(path)
			? { private: false }
			: null;
	if (!initial) {
		return false;
	}
	await route.fulfill({
		status: 200,
		headers: json,
		body:
			request.method() === "PUT"
				? (request.postData() ?? "{}")
				: JSON.stringify(initial),
	});
	return true;
}

/**
 * Resolves once the mocked API has answered `method` on `path`, so whatever
 * its handler recorded for that request is in place. Start it before the
 * action that sends the request. The page is no sign of it: an optimistic
 * update shows the change before the request reaches the mock.
 */
export function apiAnswered(page: Page, method: string, path: string) {
	return page.waitForResponse(
		(response) =>
			response.request().method() === method &&
			new URL(response.url()).pathname === path,
	);
}

/**
 * Waits for `ready` while the page's clock is paused (`page.clock.pauseAt`).
 * The store and React render on animation frames, which the paused clock
 * holds too, so each check first advances it 8 ms. At most 41 checks run, so
 * the clock moves by under 350 ms in all, however slow the machine: a timer
 * due later than that, such as a poll, cannot fire while this waits.
 */
export async function untilPaused(page: Page, ready: () => Promise<boolean>) {
	await expect
		.poll(
			async () => {
				await page.clock.runFor(8);
				return ready();
			},
			{ intervals: [250], timeout: 10_000 },
		)
		.toBe(true);
}

/**
 * Stalls a mock's reads as a slow refetch would: after `hold()`, `passed()`
 * waits until `release()`.
 */
export function heldReads() {
	let gate = Promise.resolve();
	let open = () => {};
	return {
		hold() {
			gate = new Promise((resolve) => {
				open = resolve;
			});
		},
		release: () => open(),
		passed: () => gate,
	};
}
