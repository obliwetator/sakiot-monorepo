import { adminApi } from "./api/adminApi";
import { clipsEndpoints } from "./api/clipsApi";
import { keepingEndpoints } from "./api/keepingApi";
import { membersEndpoints } from "./api/membersApi";
import { privacyEndpoints } from "./api/privacyApi";
import { recordingsEndpoints } from "./api/recordingsApi";

export type {
	AccessExplanation,
	BotLogEntry,
	CapabilityDecision,
	GuildRecordingPolicy,
	GuildVoiceSettings,
	KeepAllowance,
	KeepAllowanceChange,
	KeepAllowances,
	OperatorGuild,
	PermissionRule,
	PermissionRules,
	RuleChange,
	RuleRole,
	UserOverride,
} from "./api/adminApi";
export type { AuthDetails, SessionInfo, User } from "./api/authApi";
export type { ApiTag, RuleSubject } from "./api/baseApi";
export { BASE_API_URL } from "./api/baseApi";
export type { ClipData, PlayClipResponse } from "./api/clipsApi";
export type {
	Keeping,
	KeptRecording,
	RemovedRecording,
	RemovedRecordings,
} from "./api/keepingApi";
export type {
	GuildMember,
	GuildRole,
	MemberPage,
	RoleMember,
	RoleView,
	VoicePresence,
} from "./api/membersApi";
export type {
	ErasureStatus,
	RecordingDeletionStatus,
	RecordingOptOut,
	RecordingPrivacy,
	Removal,
} from "./api/privacyApi";
export type {
	ChannelMixGenerationSettings,
	ChannelMixParticipantSettings,
	ChannelMixResponse,
	ChannelMixScope,
	ChannelMixSourceSegment,
	ChannelMixTrack,
	CreateClipResponse,
	GenerateChannelMixBody,
	RemoveSilenceResponse,
	SessionManifest,
	SessionSegment,
	SessionWaveformResponse,
	StampData,
	VoiceEvent,
	WaveformResponse,
} from "./api/recordingsApi";

export const apiSlice = adminApi
	.injectEndpoints({ endpoints: recordingsEndpoints })
	.injectEndpoints({ endpoints: clipsEndpoints })
	.injectEndpoints({ endpoints: privacyEndpoints })
	.injectEndpoints({ endpoints: keepingEndpoints })
	.injectEndpoints({ endpoints: membersEndpoints });

export const {
	useGetAuthDetailsQuery,
	useGetCurrentGuildDirsQuery,
	useGetLiveStemsQuery,
	useGetSessionManifestQuery,
	useGetSessionChannelMixQuery,
	useGenerateSessionChannelMixMutation,
	useGetSessionWaveformQuery,
	useGetSilenceFreeSessionWaveformQuery,
	useRebuildSessionWaveformMutation,
	useRebuildSilenceFreeSessionWaveformMutation,
	useCreateSessionClipMutation,
	useGetClipsQuery,
	useComposeClipMutation,
	useGetComposeClipStatusQuery,
	useDeleteClipMutation,
	useRenameClipMutation,
	usePlayClipMutation,
	useRemoveSilenceMutation,
	useCheckSilenceFileQuery,
	useRefreshMutation,
	useEndSessionMutation,
	useGetSessionsQuery,
	useLogoutEverywhereMutation,
	useLogoutMutation,
	useCreateClipMutation,
	useGetLiveStateQuery,
	useGetRecordingEventsQuery,
	useGetWaveformQuery,
	useGetWaveformByUrlQuery,
	useLazyGetWaveformQuery,
	useGetClipWaveformQuery,
	useGetStampsQuery,
	useGetGuildCooldownQuery,
	useSetGuildCooldownMutation,
	useListUserOverridesQuery,
	useSetUserOverrideMutation,
	useDeleteUserOverrideMutation,
	useGetGuildVoiceSettingsQuery,
	useSetGuildVoiceSettingsMutation,
	useDeleteGuildVoiceSettingsMutation,
	useGetGuildRecordingPolicyQuery,
	useSetGuildRecordingPolicyMutation,
	useGetRecordingOptOutQuery,
	useSetRecordingOptOutMutation,
	useGetRecordingPrivacyQuery,
	useSetRecordingPrivacyMutation,
	useDeleteRecordingMutation,
	useGetRecordingDeletionQuery,
	useEraseSessionMutation,
	useEraseClipMutation,
	useUndoErasureMutation,
	useGetGuildRolesQuery,
	useGetRoleMembersQuery,
	useSearchGuildMembersQuery,
	useGetVoicePresenceQuery,
	useGetRoleViewQuery,
	useGetPermissionRulesQuery,
	useSetPermissionRuleMutation,
	useExplainAccessQuery,
	useGetKeepingQuery,
	useGetRemovedRecordingsInfiniteQuery,
	useKeepRecordingMutation,
	useReleaseRecordingMutation,
	useReleaseRecordingForEveryoneMutation,
	useRestoreRecordingMutation,
	useGetBotLogQuery,
	useGetKeepAllowancesQuery,
	useSetKeepAllowanceMutation,
	useGetOperatorGuildsQuery,
	useSetGuildLimitsMutation,
} = apiSlice;
