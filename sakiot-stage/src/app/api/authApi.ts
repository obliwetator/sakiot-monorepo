import type { FetchBaseQueryError } from "@reduxjs/toolkit/query/react";
import { API_ROUTES, apiUrl } from "../../api/routes";
import type { UserGuilds } from "../../Constants";
import { type ApiSchema, baseApi } from "./baseApi";

export type User = ApiSchema["UserDataForFrontEnd"];

export type AuthDetails = {
	user: User | null;
	guilds: UserGuilds[] | null;
};

export type SessionInfo = ApiSchema["SessionInfo"];

export const authApi = baseApi.injectEndpoints({
	endpoints: (builder) => ({
		refresh: builder.mutation<void, void>({
			query: () => ({ url: apiUrl(API_ROUTES.refresh), method: "POST" }),
		}),
		logout: builder.mutation<void, void>({
			query: () => ({ url: apiUrl(API_ROUTES.logout), method: "POST" }),
		}),
		getSessions: builder.query<SessionInfo[], void>({
			query: () => apiUrl(API_ROUTES.currentUserSessions),
			providesTags: ["Sessions"],
		}),
		/** Ends one session; that browser stops at its next refresh. */
		endSession: builder.mutation<void, string>({
			query: (session_id) => ({
				url: apiUrl(API_ROUTES.currentUserSession, { session_id }),
				method: "DELETE",
			}),
			invalidatesTags: ["Sessions"],
		}),
		/** Ends every session of the account; other browsers stop at their next refresh. */
		logoutEverywhere: builder.mutation<void, void>({
			query: () => ({
				url: apiUrl(API_ROUTES.currentUserSessions),
				method: "DELETE",
			}),
		}),
		// Combine the user and guilds probes into a single query to emulate the
		// existing Promise.all behavior.
		getAuthDetails: builder.query<AuthDetails, void>({
			// Invalidated when a refresh fails, so the shell drops back to the
			// login screen the moment the session expires.
			providesTags: ["Auth"],
			async queryFn(_arg, _queryApi, _extraOptions, fetchWithBQ) {
				const [userResult, guildsResult] = await Promise.all([
					fetchWithBQ(apiUrl(API_ROUTES.currentUser)),
					fetchWithBQ(apiUrl(API_ROUTES.currentUserGuilds)),
				]);

				if (userResult.error || guildsResult.error) {
					return {
						error: (userResult.error ||
							guildsResult.error) as FetchBaseQueryError,
					};
				}

				return {
					data: {
						user: userResult.data as User,
						guilds: guildsResult.data as UserGuilds[],
					},
				};
			},
		}),
	}),
});
