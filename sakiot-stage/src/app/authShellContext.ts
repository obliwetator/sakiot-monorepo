import { createContext, useContext } from "react";
import type { AuthDetails } from "./apiSlice";

export interface AuthShellState {
	authData: AuthDetails | undefined;
	isLoading: boolean;
	isLoggedIn: boolean;
}

export const AuthShellContext = createContext<AuthShellState | null>(null);

export function useAuthShell(): AuthShellState | null {
	return useContext(AuthShellContext);
}
