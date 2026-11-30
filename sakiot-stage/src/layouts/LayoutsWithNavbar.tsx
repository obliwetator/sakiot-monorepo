import type { ReactNode } from "react";
import { useDispatch } from "react-redux";
import { Outlet } from "react-router-dom";
import { useGetAuthDetailsQuery } from "../app/apiSlice";
import { isLoggedIn as hasLoggedInCookie } from "../app/authedFetch";
import { useAuthShell } from "../app/authShellContext";
import { useAppSelector } from "../app/hooks";
import { useGuildSync } from "../app/useGuildSync";
import type { UserGuilds } from "../Constants";
import ResponsiveAppBar from "../navbar";
import { setGuildSelected } from "../reducers/appSlice";

function AuthShellFallback({ isLoading }: { isLoading: boolean }) {
	return (
		<main className="mx-auto flex max-h-full min-h-[60vh] max-w-xl flex-col items-start justify-center gap-4 overflow-y-auto px-6 py-12">
			{isLoading ? (
				<p className="text-muted" role="status">
					Loading Sakiot…
				</p>
			) : (
				<>
					<h1 className="text-2xl font-semibold">Sign in to continue</h1>
					<p className="text-muted">
						You are not logged in or you are not authorized to view this content
					</p>
				</>
			)}
		</main>
	);
}

export function LayoutsWithNavbar({ children }: { children?: ReactNode }) {
	const dispatch = useDispatch();
	const guildSelected = useAppSelector((state) => state.app.guildSelected);
	const authShell = useAuthShell();
	const fallbackQuery = useGetAuthDetailsQuery(undefined, {
		skip: authShell !== null || !hasLoggedInCookie(),
	});

	const authData = authShell ? authShell.authData : fallbackQuery.data;
	const isLoading = authShell ? authShell.isLoading : fallbackQuery.isLoading;
	const isLoggedIn = authShell
		? authShell.isLoggedIn
		: !!fallbackQuery.data?.user && !fallbackQuery.isError;
	const userGuilds = authData?.guilds || null;

	useGuildSync(userGuilds);

	const setIsLoggedIn = (value: boolean | ((prev: boolean) => boolean)) => {
		if (
			value === false ||
			(typeof value === "function" && value(isLoggedIn) === false)
		) {
			window.location.reload();
		}
	};

	const setGuildSelectedAction = (guild: UserGuilds | null) => {
		dispatch(setGuildSelected(guild));
	};

	let body: ReactNode;
	if (children !== undefined) {
		body = children;
	} else if (isLoading || !isLoggedIn) {
		body = <AuthShellFallback isLoading={isLoading} />;
	} else {
		body = <Outlet />;
	}

	return (
		<div className="h-full flex flex-col">
			<ResponsiveAppBar
				isLoggedIn={isLoggedIn}
				setIsLoggedIn={setIsLoggedIn}
				guildSelected={guildSelected}
				setGuildSelected={setGuildSelectedAction}
				userGuilds={userGuilds}
				user={authData?.user ?? null}
			/>
			{/* Never scrolls, and clips so that focus or scrollIntoView cannot
			    move it either: pages fill it and scroll in their own windows.
			    Relative so that nothing absolute escapes into the document. */}
			<div
				data-testid="page-frame"
				className="relative flex-1 min-h-0 overflow-clip"
			>
				{body}
			</div>
		</div>
	);
}
