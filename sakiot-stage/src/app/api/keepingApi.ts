import { API_ROUTES, apiUrl } from "../../api/routes";
import {
	type ApiEndpointBuilder,
	type ApiSchema,
	guildScoped,
} from "./baseApi";

export type Keeping = ApiSchema["Keeping"];
export type KeptRecording = ApiSchema["KeptRecording"];
export type RemovedRecordings = ApiSchema["RemovedRecordings"];
export type RemovedRecording = ApiSchema["RemovedRecording"];

export const keepingEndpoints = (builder: ApiEndpointBuilder) => ({
	/** The guild's cap, the viewer's allowance, and what is kept. */
	getKeeping: builder.query<Keeping, string>({
		query: (guild_id) => apiUrl(API_ROUTES.keptRecordings, { guild_id }),
		providesTags: guildScoped("Keeping"),
	}),
	/** Removed recordings the viewer may keep or restore, a page at a time. */
	getRemovedRecordings: builder.infiniteQuery<
		RemovedRecordings,
		string,
		string | null
	>({
		infiniteQueryOptions: {
			initialPageParam: null,
			getNextPageParam: (page) => page.next ?? undefined,
		},
		query: ({ queryArg: guild_id, pageParam }) => {
			const url = apiUrl(API_ROUTES.removedRecordings, { guild_id });
			return pageParam ? `${url}?before=${encodeURIComponent(pageParam)}` : url;
		},
		providesTags: guildScoped("RemovedRecordings"),
	}),
	/** Keeps a recording, bringing it back if retention removed it. */
	keepRecording: builder.mutation<
		void,
		{ guild_id: string; recording_session_id: string }
	>({
		query: ({ guild_id, recording_session_id }) => ({
			url: apiUrl(API_ROUTES.keptRecording, {
				guild_id,
				recording_session_id,
			}),
			method: "PUT",
		}),
		invalidatesTags: (_r, _e, { guild_id }) => [
			...guildScoped(
				"Keeping",
				"KeepAllowances",
				"RemovedRecordings",
				"Recordings",
			)(_r, _e, guild_id),
			"Clips" as const,
		],
	}),
	/** The viewer stops keeping a recording. */
	releaseRecording: builder.mutation<
		void,
		{ guild_id: string; recording_session_id: string }
	>({
		query: ({ guild_id, recording_session_id }) => ({
			url: apiUrl(API_ROUTES.keptRecording, {
				guild_id,
				recording_session_id,
			}),
			method: "DELETE",
		}),
		invalidatesTags: guildScoped("Keeping", "KeepAllowances"),
	}),
	/** A manager stops everyone keeping a recording. */
	releaseRecordingForEveryone: builder.mutation<
		void,
		{ guild_id: string; recording_session_id: string }
	>({
		query: ({ guild_id, recording_session_id }) => ({
			url: apiUrl(API_ROUTES.keptRecordingForEveryone, {
				guild_id,
				recording_session_id,
			}),
			method: "DELETE",
		}),
		invalidatesTags: guildScoped("Keeping", "KeepAllowances"),
	}),
	/** A manager brings back a removal within the retention period. */
	restoreRecording: builder.mutation<
		void,
		{ guild_id: string; recording_session_id: string }
	>({
		query: ({ guild_id, recording_session_id }) => ({
			url: apiUrl(API_ROUTES.restoreRecording, {
				guild_id,
				recording_session_id,
			}),
			method: "POST",
		}),
		invalidatesTags: (_r, _e, { guild_id }) => [
			...guildScoped("RemovedRecordings", "Recordings")(_r, _e, guild_id),
			"Clips" as const,
		],
	}),
});
