import { API_ROUTES, apiUrl } from "../../api/routes";
import {
	type ApiEndpointBuilder,
	type ApiSchema,
	guildScoped,
	withAsRole,
} from "./baseApi";

export type GuildRole = ApiSchema["GuildRole"];
export type RoleMember = ApiSchema["RoleMember"];
export type MemberPage = ApiSchema["MemberPage"];
export type GuildMember = ApiSchema["GuildMember"];
export type VoicePresence = ApiSchema["VoicePresence"];
export type RoleView = ApiSchema["RoleView"];

export const membersEndpoints = (builder: ApiEndpointBuilder) => ({
	getGuildRoles: builder.query<GuildRole[], string>({
		query: (guild_id) => apiUrl(API_ROUTES.guildRoles, { guild_id }),
		providesTags: guildScoped("GuildRoles"),
	}),
	getRoleMembers: builder.query<
		RoleMember[],
		{ guild_id: string; role_id: string }
	>({
		query: ({ guild_id, role_id }) =>
			apiUrl(API_ROUTES.roleMembers, { guild_id, role_id }),
		providesTags: guildScoped("GuildRoles"),
	}),
	/** Manager-only member search; `q` matches names or the start of an id. */
	searchGuildMembers: builder.query<
		MemberPage,
		{ guild_id: string; q: string; offset?: number }
	>({
		query: ({ guild_id, q, offset }) => {
			const params = new URLSearchParams();
			if (q) params.set("q", q);
			if (offset) params.set("offset", String(offset));
			const search = params.toString();
			return `${apiUrl(API_ROUTES.guildMembers, { guild_id })}${search ? `?${search}` : ""}`;
		},
		providesTags: guildScoped("GuildMembers"),
	}),
	/** Who is in the voice and stage channels the viewer can view. */
	getVoicePresence: builder.query<
		VoicePresence,
		{ guild_id: string; as_role?: string }
	>({
		query: ({ guild_id, as_role }) =>
			withAsRole(apiUrl(API_ROUTES.voicePresence, { guild_id }), as_role),
		providesTags: guildScoped("VoicePresence"),
	}),
	getRoleView: builder.query<RoleView, { guild_id: string; role_id: string }>({
		query: ({ guild_id, role_id }) =>
			apiUrl(API_ROUTES.roleChannels, { guild_id, role_id }),
		// A role's decisions, like the explainer's: a saved rule or a
		// roster change must not leave a cached preview behind.
		providesTags: guildScoped("PermissionExplanation"),
	}),
});
