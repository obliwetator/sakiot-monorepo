import { FolderOpen as FolderOpenIcon } from "lucide-react";
import React from "react";
import { useLocation, useParams } from "react-router-dom";
import { useGetAuthDetailsQuery } from "../../app/apiSlice";
import { isLoggedIn as hasLoggedInCookie } from "../../app/authedFetch";
import { isFormerMember } from "../../shared/permissions";
import { Button, Drawer, useMediaQuery } from "../../shared/ui";
import { FormerMemberBanner } from "../members/FormerMemberBanner";
import { ViewAsRoleBanner } from "../members/ViewAsRoleBanner";
import { LogicalSessionPlayer } from "./LogicalSessionPlayer";
import RecordingTree from "./TreeView";
import { VoicePresencePanel } from "./VoicePresencePanel";

export function YearSelection() {
	const params = useParams();
	const location = useLocation();
	const isDesktop = useMediaQuery("(min-width: 900px)");
	const [treeOpen, setTreeOpen] = React.useState(false);
	const { data: authData } = useGetAuthDetailsQuery(undefined, {
		skip: !hasLoggedInCookie(),
	});
	const userGuilds = authData?.guilds || null;
	const former = isFormerMember(
		userGuilds?.find((guild) => guild.id === params.guild_id),
	);

	React.useEffect(() => {
		// A recording selection changes the route. Closing here also covers
		// selections initiated by keyboard or by a deep-link navigation.
		if (location.pathname) setTreeOpen(false);
	}, [location.pathname]);

	React.useEffect(() => {
		if (isDesktop) setTreeOpen(false);
	}, [isDesktop]);

	const tree = (
		<>
			{!former && <VoicePresencePanel />}
			<RecordingTree onRecordingSelect={() => setTreeOpen(false)} />
		</>
	);

	return (
		<div className="flex flex-col w-full h-full overflow-hidden">
			{!isDesktop && (
				<div className="p-2 shrink-0">
					<Button
						className="w-full"
						variant="outline"
						onPress={() => setTreeOpen(true)}
					>
						<FolderOpenIcon />
						Browse files
					</Button>
					<Drawer
						isOpen={treeOpen}
						side={"left"}
						onOpenChange={(isOpen) => {
							if (!isOpen) setTreeOpen(false);
						}}
					>
						<div className="w-70 p-2">{tree}</div>
					</Drawer>
				</div>
			)}
			<div className="p-2 min-[900px]:p-4 pb-0 shrink-0">
				<FormerMemberBanner guildId={params.guild_id ?? ""} />
				<ViewAsRoleBanner guildId={params.guild_id ?? ""} />
			</div>
			<div className="flex flex-col min-[900px]:flex-row w-full min-w-0 flex-1 min-h-0">
				{isDesktop && (
					<div
						className={
							"relative [flex:0_0_20%] min-w-55 max-w-80 h-full overflow-y-auto overflow-x-hidden [scrollbar-width:none] [-ms-overflow-style:none] [&::-webkit-scrollbar]:hidden"
						}
					>
						{tree}
					</div>
				)}

				<div
					className={
						"relative flex-1 min-w-0 min-h-0 w-full min-[900px]:w-auto px-2 min-[900px]:px-4 pb-8 overflow-y-auto overflow-x-hidden [scrollbar-width:none] [-ms-overflow-style:none] [&::-webkit-scrollbar]:hidden"
					}
				>
					{params.session_id ? (
						<LogicalSessionPlayer
							key={params.session_id}
							sessionId={params.session_id}
						/>
					) : null}
				</div>
			</div>
		</div>
	);
}
