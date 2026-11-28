import type { WebSocketRoute } from "@playwright/test";
import {
	corsHeaders,
	GUILD_ID,
	mockClipEditorApi,
} from "./clip-editor-fixture";
import { expect, test, untilPaused } from "./fixtures";

const SOCKET_URL = "ws://127.0.0.1:4174/api/realtime";

test("a jobs event refreshes a building waveform without waiting for the poll", async ({
	page,
	isMobile,
}) => {
	await mockClipEditorApi(page);
	let requests = 0;
	let finished = false;
	await page.route(
		"**/api/audio/clips/waveform/guild-123/working-source*",
		async (route) => {
			requests += 1;
			await route.fulfill({
				status: finished ? 200 : 202,
				headers: { ...corsHeaders, "Content-Type": "application/json" },
				body: JSON.stringify(
					finished
						? { progress: 100 }
						: {
								id: "job-1",
								kind: "clip_waveform",
								status: "running",
								stage: "rendering",
								progress: 30,
							},
				),
			});
		},
	);
	// The server side: ready, then every scope is subscribed.
	let socket: WebSocketRoute | undefined;
	let markSubscribed = () => {};
	const subscribed = new Promise<void>((resolve) => {
		markSubscribed = resolve;
	});
	await page.routeWebSocket(SOCKET_URL, (ws) => {
		socket = ws;
		const now = Date.now();
		ws.send(
			JSON.stringify({
				type: "ready",
				v: 1,
				user_id: "current-user",
				server_time: now,
				token_expires_at: now + 15 * 60_000,
			}),
		);
		ws.onMessage((raw) => {
			const message = JSON.parse(String(raw)) as {
				type: string;
				guild_id?: string;
			};
			if (message.type === "set_scope") {
				ws.send(
					JSON.stringify({
						type: "subscribed",
						v: 1,
						guild_id: message.guild_id,
					}),
				);
				markSubscribed();
			}
		});
	});

	// The app boots on timers, so the clip list loads in real time. The page's
	// clock pauses once realtime is live and before the clip asks for its
	// waveform. From then on it moves only frame by frame (untilPaused), far
	// too little for a poll to come due, so the only requests are the first
	// load and the refetch the event asks for. How often a live page still
	// polls is jobPollingInterval's unit test.
	await page.clock.install();
	await page.goto(`/dashboard/${GUILD_ID}/clips`);
	if (isMobile)
		await page
			.getByRole("button", { name: "Browse clips", exact: true })
			.click();
	const workingSource = page.getByRole("button", { name: /Working source/ });
	await expect(workingSource).toBeVisible();
	await subscribed;
	await page.clock.pauseAt(Date.now() + 1_000);
	await workingSource.click();
	const building = page.getByText("Building clip waveform (30%)");
	await untilPaused(page, () => building.isVisible());
	expect(requests).toBe(1);

	// The job finishes: its event refetches the waveform at once.
	finished = true;
	socket?.send(
		JSON.stringify({
			type: "changed",
			v: 1,
			guild_id: GUILD_ID,
			resource: "jobs",
			ids: ["job-1"],
		}),
	);
	const anyBuilding = page.getByText(/Building clip waveform/);
	await untilPaused(page, async () => (await anyBuilding.count()) === 0);
	expect(requests).toBe(2);
});
