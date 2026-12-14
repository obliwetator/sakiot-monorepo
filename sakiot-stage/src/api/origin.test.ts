import { expect, test } from "bun:test";
import { BASE_API_URL } from "../app/authedFetch";
import { realtimeUrl } from "../realtime/coordinator";
import { API_ROUTES, apiAbsoluteUrl } from "./routes";

test("one same-origin bundle resolves fetch, OAuth and realtime at the host root", () => {
	if (process.env.VITE_API_URL === "/api/") {
		expect(BASE_API_URL).toBe("https://stage.example.test/api/");
		expect(apiAbsoluteUrl(API_ROUTES.oauthStart)).toBe(
			"https://stage.example.test/api/oauth/start",
		);
	}
	expect(realtimeUrl("/api/", "https://preview.example.test")).toBe(
		"wss://preview.example.test/api/realtime",
	);
	expect(
		realtimeUrl("http://localhost:8900/api/", "http://localhost:3000"),
	).toBe("ws://localhost:8900/api/realtime");
});
