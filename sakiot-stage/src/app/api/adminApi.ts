import { API_ROUTES, apiUrl } from "../../api/routes";
import { authApi } from "./authApi";
import {
	type ApiSchema,
	guildScoped,
	JSON_BODY_HEADERS,
	sameSubject,
	writeEntry,
} from "./baseApi";

export type UserOverride = ApiSchema["UserOverride"];
export type GuildVoiceSettings = ApiSchema["GuildVoiceSettings"];
export type GuildRecordingPolicy = ApiSchema["GuildRecordingPolicy"];
export type PermissionRules = ApiSchema["PermissionRules"];
export type PermissionRule = ApiSchema["PermissionRule"];
export type RuleChange = ApiSchema["RuleChange"];
export type RuleRole = ApiSchema["RuleRole"];
export type AccessExplanation = ApiSchema["AccessExplanation"];
export type CapabilityDecision = ApiSchema["CapabilityDecision"];
export type BotLogEntry = ApiSchema["BotLogEntry"];
export type KeepAllowances = ApiSchema["KeepAllowances"];
export type KeepAllowance = ApiSchema["KeepAllowance"];
export type KeepAllowanceChange = ApiSchema["KeepAllowanceChange"];
export type OperatorGuild = ApiSchema["OperatorGuild"];

export const adminApi = authApi.injectEndpoints({
	endpoints: (builder) => ({
		getGuildCooldown: builder.query<ApiSchema["GuildCooldown"], string>({
			query: (guild_id) => apiUrl(API_ROUTES.guildCooldown, { guild_id }),
			providesTags: guildScoped("GuildCooldown"),
		}),
		setGuildCooldown: builder.mutation<
			void,
			{ guild_id: string; cooldown_seconds: number }
		>({
			query: ({ guild_id, cooldown_seconds }) => ({
				url: apiUrl(API_ROUTES.guildCooldown, { guild_id }),
				method: "PUT",
				headers: JSON_BODY_HEADERS,
				body: { cooldown_seconds },
			}),
			invalidatesTags: guildScoped("GuildCooldown"),
		}),
		listUserOverrides: builder.query<UserOverride[], string>({
			query: (guild_id) => apiUrl(API_ROUTES.userOverrides, { guild_id }),
			providesTags: guildScoped("UserOverrides"),
		}),
		setUserOverride: builder.mutation<
			void,
			{ guild_id: string; user_id: string; cooldown_seconds: number }
		>({
			query: ({ guild_id, user_id, cooldown_seconds }) => ({
				url: apiUrl(API_ROUTES.userOverride, { guild_id, user_id }),
				method: "PUT",
				headers: JSON_BODY_HEADERS,
				body: { cooldown_seconds },
			}),
			invalidatesTags: guildScoped("UserOverrides"),
		}),
		deleteUserOverride: builder.mutation<
			void,
			{ guild_id: string; user_id: string }
		>({
			query: ({ guild_id, user_id }) => ({
				url: apiUrl(API_ROUTES.userOverride, { guild_id, user_id }),
				method: "DELETE",
			}),
			invalidatesTags: guildScoped("UserOverrides"),
		}),
		getGuildVoiceSettings: builder.query<GuildVoiceSettings, string>({
			query: (guild_id) => apiUrl(API_ROUTES.guildVoiceSettings, { guild_id }),
			providesTags: guildScoped("GuildVoiceSettings"),
		}),
		setGuildVoiceSettings: builder.mutation<
			GuildVoiceSettings,
			{ guild_id: string; pending_cap_seconds: number }
		>({
			query: ({ guild_id, pending_cap_seconds }) => ({
				url: apiUrl(API_ROUTES.guildVoiceSettings, { guild_id }),
				method: "PUT",
				headers: JSON_BODY_HEADERS,
				body: { pending_cap_seconds },
			}),
			invalidatesTags: guildScoped("GuildVoiceSettings"),
		}),
		deleteGuildVoiceSettings: builder.mutation<GuildVoiceSettings, string>({
			query: (guild_id) => ({
				url: apiUrl(API_ROUTES.guildVoiceSettings, { guild_id }),
				method: "DELETE",
			}),
			invalidatesTags: guildScoped("GuildVoiceSettings"),
		}),
		getGuildRecordingPolicy: builder.query<GuildRecordingPolicy, string>({
			query: (guild_id) =>
				apiUrl(API_ROUTES.guildRecordingPolicy, { guild_id }),
			providesTags: guildScoped("GuildRecordingPolicy"),
		}),
		setGuildRecordingPolicy: builder.mutation<
			GuildRecordingPolicy,
			{
				guild_id: string;
				excluded_channel_ids: string[];
				notice_delivery: GuildRecordingPolicy["notice_delivery"];
			}
		>({
			query: ({ guild_id, excluded_channel_ids, notice_delivery }) => ({
				url: apiUrl(API_ROUTES.guildRecordingPolicy, { guild_id }),
				method: "PUT",
				body: { excluded_channel_ids, notice_delivery },
			}),
			invalidatesTags: guildScoped("GuildRecordingPolicy"),
		}),
		getPermissionRules: builder.query<PermissionRules, string>({
			query: (guild_id) => apiUrl(API_ROUTES.permissionRules, { guild_id }),
			providesTags: guildScoped("PermissionRules"),
		}),
		/**
		 * Sets one rule; allowing and denying nothing deletes it. The cached
		 * rules take the change as it is sent, so an editor that drops its draft
		 * once saved shows the saved rule, not the old one until the refetch.
		 */
		setPermissionRule: builder.mutation<
			void,
			RuleChange & { guild_id: string }
		>({
			query: ({ guild_id, ...rule }) => ({
				url: apiUrl(API_ROUTES.permissionRules, { guild_id }),
				method: "PUT",
				body: rule,
			}),
			onQueryStarted({ guild_id, ...change }, api) {
				const channel = change.channel_id ?? null;
				const user = authApi.endpoints.getAuthDetails.select()(api.getState())
					.data?.user;
				const patch = api.dispatch(
					adminApi.util.updateQueryData(
						"getPermissionRules",
						guild_id,
						({ rules }) =>
							writeEntry(
								rules,
								(rule) =>
									(rule.channel_id ?? null) === channel &&
									sameSubject(rule.subject, change.subject),
								(rule) =>
									change.allow.length === 0 && change.deny.length === 0
										? null
										: {
												name: null,
												reaches_nobody: false,
												...rule,
												...change,
												updated_by: user?.user_id ?? "",
												updated_at: new Date().toISOString(),
											},
							),
					),
				);
				api.queryFulfilled.catch(patch.undo);
			},
			invalidatesTags: guildScoped("PermissionRules", "PermissionExplanation"),
		}),
		/** What a member (`user_id`) or a role (`role_id`) holds, and why. */
		explainAccess: builder.query<
			AccessExplanation,
			{ guild_id: string; user_id?: string; role_id?: string }
		>({
			query: ({ guild_id, user_id, role_id }) => {
				const params = new URLSearchParams();
				if (user_id) params.set("user_id", user_id);
				if (role_id) params.set("role_id", role_id);
				return `${apiUrl(API_ROUTES.permissionExplanation, { guild_id })}?${params}`;
			},
			providesTags: guildScoped("PermissionExplanation"),
		}),
		getBotLog: builder.query<BotLogEntry[], string>({
			query: (guild_id) => apiUrl(API_ROUTES.botLog, { guild_id }),
		}),
		getKeepAllowances: builder.query<KeepAllowances, string>({
			query: (guild_id) => apiUrl(API_ROUTES.keepAllowances, { guild_id }),
			providesTags: guildScoped("KeepAllowances"),
		}),
		/** Sets one allowance; null removes it. Cached as sent, like a rule. */
		setKeepAllowance: builder.mutation<
			void,
			KeepAllowanceChange & { guild_id: string }
		>({
			query: ({ guild_id, ...change }) => ({
				url: apiUrl(API_ROUTES.keepAllowances, { guild_id }),
				method: "PUT",
				body: change,
			}),
			onQueryStarted({ guild_id, subject, allowance }, api) {
				const patch = api.dispatch(
					adminApi.util.updateQueryData(
						"getKeepAllowances",
						guild_id,
						({ allowances }) =>
							writeEntry(
								allowances,
								(entry) => sameSubject(entry.subject, subject),
								(entry) =>
									allowance == null
										? null
										: {
												name: null,
												reaches_nobody: false,
												...entry,
												subject,
												allowance,
											},
							),
					),
				);
				api.queryFulfilled.catch(patch.undo);
			},
			invalidatesTags: guildScoped("KeepAllowances", "Keeping"),
		}),
		getOperatorGuilds: builder.query<OperatorGuild[], void>({
			query: () => apiUrl(API_ROUTES.operatorGuilds),
			providesTags: ["OperatorGuilds"],
		}),
		/** How many recordings a guild may keep: operators only. Cached as sent. */
		setGuildLimits: builder.mutation<
			void,
			{
				guild_id: string;
				kept_recordings: number;
				retention_days: number | null;
			}
		>({
			query: ({ guild_id, kept_recordings, retention_days }) => ({
				url: apiUrl(API_ROUTES.guildLimits, { guild_id }),
				method: "PUT",
				body: { kept_recordings, retention_days },
			}),
			onQueryStarted({ guild_id, kept_recordings, retention_days }, api) {
				const patch = api.dispatch(
					adminApi.util.updateQueryData(
						"getOperatorGuilds",
						undefined,
						(guilds) => {
							const guild = guilds.find((g) => g.guild_id === guild_id);
							if (!guild) return;
							guild.kept_recordings_cap = kept_recordings;
							guild.retention_days = retention_days;
						},
					),
				);
				api.queryFulfilled.catch(patch.undo);
			},
			invalidatesTags: (_r, _e, { guild_id }) => [
				"OperatorGuilds" as const,
				...guildScoped("Keeping", "KeepAllowances")(_r, _e, guild_id),
			],
		}),
	}),
});
