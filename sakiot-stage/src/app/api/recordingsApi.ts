import { API_ROUTES, apiUrl } from "../../api/routes";
import type { Channels } from "../../Constants";
import type { MediaJobStatus } from "../mediaJobs";
import {
	type ApiEndpointBuilder,
	type ApiSchema,
	guildScoped,
	JSON_BODY_HEADERS,
	jobTags,
	withAsRole,
} from "./baseApi";

export type RemoveSilenceResponse =
	| ApiSchema["RemoveSilenceResponse"]
	| MediaJobStatus;
export type CreateClipResponse = ApiSchema["CreateClipResponse"];
export type VoiceEvent = ApiSchema["VoiceEventDto"];
export type SessionManifest = ApiSchema["SessionManifestDto"];
export type SessionSegment = ApiSchema["SessionSegmentDto"];
export type SessionWaveformResponse = ApiSchema["SessionWaveformResponse"];
export type ChannelMixResponse = ApiSchema["ChannelMixResponse"];
export type ChannelMixScope = ApiSchema["ChannelMixScope"];
export type ChannelMixTrack = ApiSchema["ChannelMixTrack"];
export type ChannelMixSourceSegment = ApiSchema["ChannelMixSourceSegment"];
export type ChannelMixParticipantSettings =
	ApiSchema["ChannelMixParticipantSettings"];
export type ChannelMixGenerationSettings =
	ApiSchema["ChannelMixGenerationSettings"];
export type GenerateChannelMixBody = ApiSchema["GenerateChannelMixBody"];
export type StampData = ApiSchema["StampInfo"];

export interface WaveformResponse {
	progress: number;
	data?: string;
	error?: string;
	/** The media job building it, until the data is ready (a 202 job status). */
	id?: string;
	/**
	 * False while a live recording has no waveform. The recorder writes one as
	 * it records, so this means it failed or predates that; the waveform is
	 * built from the audio once the recording ends.
	 */
	built?: false;
}

export const recordingsEndpoints = (builder: ApiEndpointBuilder) => ({
	removeSilence: builder.mutation<
		RemoveSilenceResponse,
		{
			guild_id: string;
			channel_id: string;
			year: string;
			month: number;
			file_name: string;
			idempotency_key: string;
		}
	>({
		query: ({
			guild_id,
			channel_id,
			year,
			month,
			file_name,
			idempotency_key,
		}) => ({
			url: apiUrl(API_ROUTES.removeSilence, {
				guild_id,
				channel_id,
				year,
				month,
				file_name,
			}),
			method: "POST",
			headers: {
				Accept: "application/json",
				"Content-Type": "application/json",
				"Idempotency-Key": idempotency_key,
			},
		}),
	}),
	getCurrentGuildDirs: builder.query<
		Channels[],
		{ guild_id: string; as_role?: string }
	>({
		query: ({ guild_id, as_role }) =>
			withAsRole(apiUrl(API_ROUTES.currentGuildDirs, { guild_id }), as_role),
		providesTags: guildScoped("Recordings"),
	}),
	getLiveStems: builder.query<string[], { guild_id: string; as_role?: string }>(
		{
			query: ({ guild_id, as_role }) =>
				withAsRole(apiUrl(API_ROUTES.liveStems, { guild_id }), as_role),
			providesTags: guildScoped("LiveStems"),
		},
	),
	/**
	 * One session's recording-tree entry (null when missing or not visible),
	 * for patching cached trees after a realtime event.
	 */
	getSessionListingEntry: builder.query<
		Channels | null,
		{ guild_id: string; recording_session_id: string; as_role?: string }
	>({
		query: ({ guild_id, recording_session_id, as_role }) =>
			withAsRole(
				apiUrl(API_ROUTES.sessionListingEntry, {
					guild_id,
					recording_session_id,
				}),
				as_role,
			),
		keepUnusedDataFor: 0,
	}),
	getSessionManifest: builder.query<SessionManifest, string>({
		query: (recording_session_id) =>
			apiUrl(API_ROUTES.sessionManifest, { recording_session_id }),
		providesTags: (_result, _error, id) => [{ type: "Session", id }],
	}),
	getSessionChannelMix: builder.query<
		ChannelMixResponse,
		{ recording_session_id: string; scope?: ChannelMixScope }
	>({
		query: ({ recording_session_id, scope = "all_recordings" }) =>
			`${apiUrl(API_ROUTES.sessionChannelMix, { recording_session_id })}?scope=${scope}`,
		providesTags: (result) => jobTags(result?.job_id),
	}),
	generateSessionChannelMix: builder.mutation<
		ChannelMixResponse | MediaJobStatus,
		{
			recording_session_id: string;
			scope?: ChannelMixScope;
			body?: GenerateChannelMixBody;
		}
	>({
		query: ({ recording_session_id, scope = "all_recordings", body }) => ({
			url: `${apiUrl(API_ROUTES.sessionChannelMix, { recording_session_id })}?scope=${scope}`,
			method: "POST",
			...(body ? { body } : {}),
		}),
	}),
	getSessionWaveform: builder.query<SessionWaveformResponse, string>({
		query: (recording_session_id) =>
			apiUrl(API_ROUTES.sessionWaveform, { recording_session_id }),
		providesTags: (result, _error, id) => [
			{ type: "Session", id },
			...jobTags(result?.job_id),
		],
	}),
	getSilenceFreeSessionWaveform: builder.query<SessionWaveformResponse, string>(
		{
			query: (recording_session_id) =>
				apiUrl(API_ROUTES.sessionSilenceFreeWaveform, {
					recording_session_id,
				}),
			providesTags: (result) => jobTags(result?.job_id),
		},
	),
	rebuildSessionWaveform: builder.mutation<MediaJobStatus, string>({
		query: (recording_session_id) => ({
			url: apiUrl(API_ROUTES.sessionWaveformRebuild, {
				recording_session_id,
			}),
			method: "POST",
		}),
	}),
	rebuildSilenceFreeSessionWaveform: builder.mutation<MediaJobStatus, string>({
		query: (recording_session_id) => ({
			url: apiUrl(API_ROUTES.sessionSilenceFreeWaveformRebuild, {
				recording_session_id,
			}),
			method: "POST",
		}),
	}),
	createSessionClip: builder.mutation<
		CreateClipResponse,
		{
			recording_session_id: string;
			start: number;
			end: number;
			name?: string;
			silence_free?: boolean;
		}
	>({
		query: ({ recording_session_id, start, end, name, silence_free }) => ({
			url: apiUrl(API_ROUTES.sessionClips, { recording_session_id }),
			method: "POST",
			headers: JSON_BODY_HEADERS,
			body: { start, end, name, silence_free },
		}),
		invalidatesTags: ["Clips"],
	}),
	getStamps: builder.query<StampData[], { guild_id: string; as_role?: string }>(
		{
			query: ({ guild_id, as_role }) => ({
				url: withAsRole(apiUrl(API_ROUTES.stamps, { guild_id }), as_role),
			}),
			providesTags: guildScoped("Stamps"),
		},
	),
	checkSilenceFile: builder.query<
		void,
		{
			guild_id: string;
			channel_id: string;
			year: string;
			month: number;
			file_name: string;
		}
	>({
		query: ({ guild_id, channel_id, year, month, file_name }) => ({
			url: `${apiUrl(API_ROUTES.audio, {
				guild_id,
				channel_id,
				year,
				month,
				file_name: `${file_name}.ogg`,
			})}?silence=true`,
			method: "HEAD",
		}),
	}),
	getRecordingEvents: builder.query<
		VoiceEvent[],
		{
			guild_id: string;
			channel_id: string;
			year: string;
			month: number;
			file_name: string;
			user_id?: string;
		}
	>({
		query: ({ guild_id, channel_id, year, month, file_name, user_id }) => ({
			url: `${apiUrl(API_ROUTES.recordingEvents, {
				guild_id,
				channel_id,
				year,
				month,
				stem: file_name,
			})}${user_id ? `?user_id=${user_id}` : ""}`,
		}),
	}),
	getLiveState: builder.query<
		{ live: boolean; started_at: number | null; ended_at: number | null },
		{
			guild_id: string;
			channel_id: string;
			year: string;
			month: number;
			file_name: string;
		}
	>({
		query: ({ guild_id, channel_id, year, month, file_name }) => ({
			url: apiUrl(API_ROUTES.liveState, {
				guild_id,
				channel_id,
				year,
				month,
				stem: file_name,
			}),
		}),
		providesTags: guildScoped("LiveState"),
	}),
	getWaveform: builder.query<
		WaveformResponse,
		{
			guild_id: string;
			channel_id: string;
			year: string;
			month: number;
			file_name: string;
			timestamp?: number;
			silence?: boolean;
		}
	>({
		query: ({
			guild_id,
			channel_id,
			year,
			month,
			file_name,
			timestamp,
			silence,
		}) => {
			const qs = new URLSearchParams();
			if (timestamp) qs.set("t", String(timestamp));
			if (silence) qs.set("silence", "true");
			const suffix = qs.toString() ? `?${qs}` : "";
			return {
				url: `${apiUrl(API_ROUTES.recordingWaveform, {
					guild_id,
					channel_id,
					year,
					month,
					file: file_name,
				})}${suffix}`,
			};
		},
		providesTags: (result) => jobTags(result?.id),
	}),
	// Channel-mix source metadata already contains the canonical root-relative
	// waveform URL. Keep those requests in RTK Query's cache too so the same
	// physical source can be rendered in both the track and source rows without
	// starting another fetch (or another server-side build).
	getWaveformByUrl: builder.query<WaveformResponse, string>({
		query: (url) => url.replace(/^\/api\//, ""),
		providesTags: (result) => jobTags(result?.id),
	}),
});
