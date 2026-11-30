import type {
	BaseQueryFn,
	EndpointBuilder,
	FetchArgs,
	FetchBaseQueryError,
} from "@reduxjs/toolkit/query/react";
import { createApi, fetchBaseQuery } from "@reduxjs/toolkit/query/react";
import type { components } from "../../api/openapi";
import {
	BASE_API_URL,
	currentAccountEpoch,
	getCsrfToken,
	healCsrfToken,
	refreshSession,
} from "../authedFetch";
import { retryWhileMembershipLoads } from "../membershipRetry";

export { BASE_API_URL };

export type ApiSchema = components["schemas"];
export type RuleSubject = ApiSchema["RuleSubject"];

const baseQuery = fetchBaseQuery({
	baseUrl: BASE_API_URL,
	fetchFn: async (input, init) => {
		const epoch = currentAccountEpoch();
		const response = await fetch(input, { ...init, credentials: "include" });
		healCsrfToken(response, epoch);
		return response;
	},
});

function withCsrfHeader(args: string | FetchArgs): string | FetchArgs {
	if (typeof args === "string") return args;

	const method = (args.method || "GET").toUpperCase();
	if (method === "GET" || method === "HEAD") return args;

	const csrf = getCsrfToken();
	if (!csrf) return args;

	const headers = new Headers(args.headers as HeadersInit | undefined);
	headers.set("X-CSRF-Token", csrf);
	return { ...args, headers };
}

/**
 * Set once per expiry episode so the invalidated auth probe, which itself 401s
 * and fails its own refresh, cannot trigger another invalidation. A successful
 * refresh (a new session) clears it.
 */
let sessionExpiryHandled = false;

/** Reads may be repeated; writes never are. */
function isRead(args: string | FetchArgs): boolean {
	if (typeof args === "string") return true;
	const method = (args.method || "GET").toUpperCase();
	return method === "GET" || method === "HEAD";
}

/** The auth probe: a success means the document now has a live session. */
function isAuthProbe(args: string | FetchArgs): boolean {
	const url = typeof args === "string" ? args : args.url;
	return url.endsWith("users/current");
}

export const baseQueryWithReauth: BaseQueryFn<
	string | FetchArgs,
	unknown,
	FetchBaseQueryError
> = async (args, api, extraOptions) => {
	const request = () => baseQuery(withCsrfHeader(args), api, extraOptions);
	let result = isRead(args)
		? await retryWhileMembershipLoads(request, api.signal)
		: await request();

	// A successful auth probe means a session was re-established inside this
	// document (OAuth popup or dev login without a reload), so the next expiry
	// must be able to flip the shell again.
	if (!result.error && sessionExpiryHandled && isAuthProbe(args)) {
		sessionExpiryHandled = false;
	}

	if (result.error && result.error.status === 401) {
		const outcome = await refreshSession();
		if (outcome === "refreshed") {
			sessionExpiryHandled = false;
			result = await baseQuery(withCsrfHeader(args), api, extraOptions);
		} else if (outcome === "session-ended" && !sessionExpiryHandled) {
			// A network error or 5xx from /refresh is temporary: the request
			// fails, but the session (and any drafts) stay.
			// The refresh token is gone too: the session is over. Drop the
			// cached auth details so the shell renders the logged-out state
			// instead of a logged-in UI whose every action 401s.
			sessionExpiryHandled = true;
			api.dispatch(baseApi.util.invalidateTags(["Auth"]));
		}
	}
	return result;
};

/** Two constants, not one: unifying them would change what requests send. */
export const JSON_BODY_HEADERS = {
	"Content-Type": "application/json",
} as const;
export const JSON_HEADERS = {
	Accept: "application/json",
	...JSON_BODY_HEADERS,
} as const;

export const TAG_TYPES = [
	"Auth",
	"Sessions",
	"Clips",
	"GuildCooldown",
	"UserOverrides",
	"GuildVoiceSettings",
	"GuildRecordingPolicy",
	"RecordingOptOut",
	/** Who may hear the viewer's own recordings in the guild. */
	"RecordingPrivacy",
	"Recordings",
	"LiveStems",
	"LiveState",
	"Stamps",
	"GuildRoles",
	/** Member search over the guild roster. */
	"GuildMembers",
	/** Who is in the guild's voice and stage channels. */
	"VoicePresence",
	/** Sakiot's own permission rules, as the rule editor shows them. */
	"PermissionRules",
	/**
	 * What a member or a role holds, and what decided it: the rule
	 * explainer and the Members page's role preview.
	 */
	"PermissionExplanation",
	/** The guild's cap, the viewer's allowance and the kept recordings. */
	"Keeping",
	/** Removed recordings the viewer may keep or restore. */
	"RemovedRecordings",
	/** How many recordings each member may keep, as managers set it. */
	"KeepAllowances",
	/** Every guild's limits, for the bot's operators. */
	"OperatorGuilds",
	/** One recording session's manifest and waveform, by session id. */
	"Session",
	/**
	 * A background job a page is waiting on, by job id: realtime `jobs`
	 * events refresh exactly the queries still waiting on that job.
	 */
	"Job",
] as const;

export type ApiTag = (typeof TAG_TYPES)[number];

/** The `Job` tag of a response that is still waiting on a job, if any. */
export const jobTags = (jobId: string | null | undefined) =>
	jobId ? [{ type: "Job" as const, id: jobId }] : [];

/** Tags for anything scoped to one guild, given the id bare or in an object. */
export const guildScoped =
	(...types: ApiTag[]) =>
	(_result: unknown, _error: unknown, arg: string | { guild_id: string }) => {
		const id = typeof arg === "string" ? arg : arg.guild_id;
		return types.map((type) => ({ type, id }));
	};

/** Append the admin "view as role" query parameter when one is set. */
export const withAsRole = (url: string, as_role?: string): string =>
	`${url}${as_role ? `?as_role=${as_role}` : ""}`;

export const sameSubject = (a: RuleSubject, b: RuleSubject) =>
	a.kind === b.kind && (a.id ?? null) === (b.id ?? null);

/**
 * Replaces the entry `matches` finds with what `write` makes of it (adding
 * one when none matches), or removes it when `write` gives null.
 */
export function writeEntry<T>(
	list: T[],
	matches: (entry: T) => boolean,
	write: (entry: T | undefined) => T | null,
) {
	const at = list.findIndex(matches);
	const next = write(at === -1 ? undefined : list[at]);
	if (at === -1) {
		if (next) list.push(next);
	} else if (next) list[at] = next;
	else list.splice(at, 1);
}

export const baseApi = createApi({
	reducerPath: "api",
	baseQuery: baseQueryWithReauth,
	tagTypes: TAG_TYPES,
	endpoints: () => ({}),
});

export type ApiEndpointBuilder = EndpointBuilder<
	typeof baseQueryWithReauth,
	ApiTag,
	"api"
>;
