import { useEffect, useRef } from "react";
import {
	createBrowserRouter,
	createRoutesFromElements,
	RouterProvider,
} from "react-router-dom";
import { AuthShellContext } from "./app/authShellContext";
import { BundleUpdatePrompt } from "./app/BundleUpdatePrompt";
import { useAuthBootstrap } from "./app/useAuthBootstrap";
import {
	dropPreviousAccountData,
	useCrossTabLogin,
	useRealtime,
} from "./realtime/useRealtime";
import { appRoutesElement } from "./routes/AppRoutes";

// A data router so route-level hooks (useBlocker and friends) work; the route
// tree itself is the same declarative <Route> elements from AppRoutes.
const mainRouter = createBrowserRouter(
	createRoutesFromElements(appRoutesElement),
);

function AuthenticatedApp() {
	const { authData, isLoading, isLoggedIn } = useAuthBootstrap();
	const previousUser = useRef<string | null | undefined>(undefined);
	const userId = isLoggedIn ? authData?.user?.user_id : null;
	useEffect(() => {
		if (isLoading) return;
		const previous = previousUser.current;
		previousUser.current = userId;
		// An initial loader joins the auth probe itself. A later login/account
		// change must rerun loaders which previously had no authorized session,
		// and must not keep showing the previous account's data.
		if (previous !== undefined && userId && previous !== userId) {
			if (previous) dropPreviousAccountData();
			void mainRouter.revalidate();
		}
	}, [isLoading, userId]);
	useCrossTabLogin();
	useRealtime(mainRouter, userId);

	return (
		<AuthShellContext.Provider value={{ authData, isLoading, isLoggedIn }}>
			<RouterProvider router={mainRouter} />
			<BundleUpdatePrompt />
			{isLoggedIn && authData?.user?.is_dev && (
				<div className="fixed bottom-4 right-4 bg-danger text-canvas px-2 py-1 rounded-[1px] font-bold z-9999 pointer-events-none">
					DEV ACCOUNT
				</div>
			)}
		</AuthShellContext.Provider>
	);
}

export default AuthenticatedApp;
