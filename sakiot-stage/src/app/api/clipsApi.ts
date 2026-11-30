import { API_ROUTES, apiUrl } from "../../api/routes";
import {
	type ApiEndpointBuilder,
	type ApiSchema,
	guildScoped,
	JSON_BODY_HEADERS,
	JSON_HEADERS,
	jobTags,
	withAsRole,
} from "./baseApi";
import type { CreateClipResponse, WaveformResponse } from "./recordingsApi";

export type PlayClipResponse = ApiSchema["PlayClipResponse"];
export type ClipData = ApiSchema["ClipInfo"];

export const clipsEndpoints = (builder: ApiEndpointBuilder) => ({
	playClip: builder.mutation<
		PlayClipResponse,
		{ guild_id: string; clip_id: string }
	>({
		query: ({ guild_id, clip_id }) => ({
			url: apiUrl(API_ROUTES.clipPlay, { guild_id, clip_id }),
			method: "POST",
			headers: { Accept: "application/json" },
		}),
	}),
	getClips: builder.query<ClipData[], { guild_id: string; as_role?: string }>({
		query: ({ guild_id, as_role }) => ({
			url: withAsRole(apiUrl(API_ROUTES.clips, { guild_id }), as_role),
		}),
		providesTags: guildScoped("Clips"),
	}),
	composeClip: builder.mutation<
		ApiSchema["ComposeClipAccepted"],
		{
			guild_id: string;
			body: ApiSchema["ComposeClipBody"];
			idempotency_key: string;
		}
	>({
		query: ({ guild_id, body, idempotency_key }) => ({
			url: apiUrl(API_ROUTES.clipCompose, { guild_id }),
			method: "POST",
			headers: {
				"Idempotency-Key": idempotency_key,
				Accept: "application/json",
				"Content-Type": "application/json",
			},
			body,
		}),
	}),
	getComposeClipStatus: builder.query<
		ApiSchema["ComposeClipStatus"],
		{ guild_id: string; clip_id: string }
	>({
		query: ({ guild_id, clip_id }) => ({
			url: apiUrl(API_ROUTES.clipComposeStatus, { guild_id, clip_id }),
		}),
		// `clip_id` is the export job's id.
		providesTags: (_result, _error, { clip_id }) => jobTags(clip_id),
	}),
	deleteClip: builder.mutation<void, { guild_id: string; file_name: string }>({
		query: ({ guild_id, file_name }) => ({
			url: apiUrl(API_ROUTES.clip, { guild_id, clip_id: file_name }),
			method: "DELETE",
		}),
		invalidatesTags: ["Clips"],
	}),
	renameClip: builder.mutation<
		void,
		{ guild_id: string; clip_id: string; name: string }
	>({
		query: ({ guild_id, clip_id, name }) => ({
			url: apiUrl(API_ROUTES.clip, { guild_id, clip_id }),
			method: "PUT",
			headers: JSON_BODY_HEADERS,
			body: { name },
		}),
		invalidatesTags: ["Clips"],
	}),
	createClip: builder.mutation<
		CreateClipResponse,
		{
			guild_id: string;
			channel_id: string;
			year: string;
			month: number;
			file_name: string;
			start: number;
			end: number;
			name?: string;
		}
	>({
		query: ({
			guild_id,
			channel_id,
			year,
			month,
			file_name,
			start,
			end,
			name,
		}) => ({
			url: apiUrl(API_ROUTES.clipCreate, {
				guild_id,
				channel_id,
				year,
				month,
				file_name,
			}),
			method: "POST",
			headers: JSON_HEADERS,
			body: { start, end, name },
		}),
		invalidatesTags: ["Clips"],
	}),
	// Clips are their own trimmed file, keyed by clip_id — separate endpoint
	// from the recording waveform (which needs channel_id/year/month).
	getClipWaveform: builder.query<
		WaveformResponse,
		{ guild_id: string; clip_id: string; timestamp?: number }
	>({
		query: ({ guild_id, clip_id, timestamp }) => {
			const qs = new URLSearchParams();
			if (timestamp) qs.set("t", String(timestamp));
			const suffix = qs.toString() ? `?${qs}` : "";
			return {
				url: `${apiUrl(API_ROUTES.clipWaveform, { guild_id, clip_id })}${suffix}`,
			};
		},
		providesTags: (result) => jobTags(result?.id),
	}),
});
