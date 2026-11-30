import { API_ROUTES, apiUrl } from "../../api/routes";
import {
	type ApiEndpointBuilder,
	type ApiSchema,
	guildScoped,
	jobTags,
} from "./baseApi";

export type RecordingOptOut = ApiSchema["RecordingOptOut"];
export type RecordingPrivacy = ApiSchema["RecordingPrivacy"];
export type RecordingDeletionStatus = ApiSchema["RecordingDeletionStatus"];
export type ErasureStatus = ApiSchema["ErasureStatus"];
/** Why one of the viewer's own sessions is hidden from everyone else. */
export type Removal = ApiSchema["Removal"];

export const privacyEndpoints = (builder: ApiEndpointBuilder) => ({
	getRecordingOptOut: builder.query<RecordingOptOut, string>({
		query: (guild_id) => apiUrl(API_ROUTES.recordingOptOut, { guild_id }),
		providesTags: guildScoped("RecordingOptOut"),
	}),
	setRecordingOptOut: builder.mutation<
		RecordingOptOut,
		{ guild_id: string; opted_out: boolean }
	>({
		query: ({ guild_id, opted_out }) => ({
			url: apiUrl(API_ROUTES.recordingOptOut, { guild_id }),
			method: "PUT",
			body: { opted_out },
		}),
		invalidatesTags: guildScoped("RecordingOptOut"),
	}),
	getRecordingPrivacy: builder.query<RecordingPrivacy, string>({
		query: (guild_id) => apiUrl(API_ROUTES.recordingPrivacy, { guild_id }),
		providesTags: guildScoped("RecordingPrivacy"),
	}),
	setRecordingPrivacy: builder.mutation<
		RecordingPrivacy,
		{ guild_id: string; private: boolean }
	>({
		query: ({ guild_id, private: keepPrivate }) => ({
			url: apiUrl(API_ROUTES.recordingPrivacy, { guild_id }),
			method: "PUT",
			body: { private: keepPrivate },
		}),
		invalidatesTags: guildScoped("RecordingPrivacy"),
	}),
	deleteRecording: builder.mutation<
		RecordingDeletionStatus,
		{ guild_id: string; recording_session_id: string }
	>({
		query: ({ guild_id, recording_session_id }) => ({
			url: apiUrl(API_ROUTES.deleteRecording, {
				guild_id,
				recording_session_id,
			}),
			method: "DELETE",
		}),
		// "Clips" stays untagged: getClips provides the bare tag, which an
		// id-scoped invalidation would not match. A removal frees its keeps.
		invalidatesTags: (_r, _e, { guild_id }) => [
			...guildScoped("Recordings", "RemovedRecordings", "Keeping")(
				_r,
				_e,
				guild_id,
			),
			"Clips" as const,
		],
	}),
	/** The speaker erases their own session: hidden from everyone else now. */
	eraseSession: builder.mutation<
		ErasureStatus,
		{ guild_id: string; recording_session_id: string }
	>({
		query: ({ guild_id, recording_session_id }) => ({
			url: apiUrl(API_ROUTES.sessionErasure, {
				guild_id,
				recording_session_id,
			}),
			method: "POST",
		}),
		invalidatesTags: (_r, _e, { guild_id, recording_session_id }) => [
			{ type: "Recordings" as const, id: guild_id },
			{ type: "Stamps" as const, id: guild_id },
			{ type: "Keeping" as const, id: guild_id },
			{ type: "Session" as const, id: recording_session_id },
			"Clips" as const,
		],
	}),
	/** The speaker erases a clip of their voice, and what was made of it. */
	eraseClip: builder.mutation<
		ErasureStatus,
		{ guild_id: string; clip_id: string }
	>({
		query: ({ guild_id, clip_id }) => ({
			url: apiUrl(API_ROUTES.clipErasure, { guild_id, clip_id }),
			method: "POST",
		}),
		invalidatesTags: ["Clips"],
	}),
	/** Undoes an erasure while its grace period lasts. */
	undoErasure: builder.mutation<
		ErasureStatus,
		{ guild_id: string; erasure_id: string }
	>({
		query: ({ guild_id, erasure_id }) => ({
			url: apiUrl(API_ROUTES.erasure, { guild_id, erasure_id }),
			method: "DELETE",
		}),
		invalidatesTags: (result, _e, { guild_id }) => [
			{ type: "Recordings" as const, id: guild_id },
			{ type: "Stamps" as const, id: guild_id },
			result?.recording_session_id
				? { type: "Session" as const, id: result.recording_session_id }
				: ("Session" as const),
			"Clips" as const,
		],
	}),
	getRecordingDeletion: builder.query<
		RecordingDeletionStatus,
		{ guild_id: string; job_id: string }
	>({
		query: ({ guild_id, job_id }) =>
			apiUrl(API_ROUTES.recordingDeletion, { guild_id, job_id }),
		providesTags: (_result, _error, { job_id }) => jobTags(job_id),
	}),
});
