import { expect, test } from "bun:test";
import { canRecover, protectDraft } from "./assetRecovery";

test("a 45-day-old tab needs a different bundle and only reloads once per target", async () => {
	const values = new Map<string, string>();
	const storage = () => ({
		getItem: (key: string) => values.get(key) ?? null,
		setItem: (key: string, value: string) => {
			values.set(key, value);
		},
	});
	const day = 86400000;
	const current = "release-0";
	const publishedAt = 45 * day;
	let now = 45 * day - 1;
	const read = async () => (now >= publishedAt ? "release-1" : current);
	expect(await canRecover(current, read, storage)).toBe(false);
	now++;
	expect(await canRecover(current, read, storage)).toBe(true);
	expect(await canRecover(current, read, storage)).toBe(false);
	expect(
		await canRecover(current, read, () => {
			throw new Error("denied");
		}),
	).toBe(false);
});

test("a draft blocks refresh before or during version lookup", async () => {
	const storage = () => ({
		getItem: () => null,
		setItem: () => {
			throw Error("unexpected write");
		},
	});
	const unblock = protectDraft();
	let requests = 0;
	await canRecover(
		"old",
		async () => {
			requests++;
			return "new";
		},
		storage,
	);
	unblock();
	expect(requests).toBe(0);
	let release: () => void = () => {};
	let writes = 0;
	expect(
		await canRecover(
			"old",
			async () => {
				release = protectDraft();
				return "new";
			},
			() => ({
				getItem: () => null,
				setItem: () => {
					writes++;
				},
			}),
		),
	).toBe(false);
	release();
	expect(writes).toBe(0);
});
