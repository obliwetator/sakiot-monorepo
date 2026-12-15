import { StrictMode } from "react";
import ReactDOM from "react-dom/client";
import { Provider } from "react-redux";
import "@fontsource-variable/inter";
import App from "./App";
import "./index.css";

import { reportAssetFailure } from "./app/assetRecovery";
import { ErrorBoundary } from "./app/ErrorBoundary";
import { store } from "./store";

window.addEventListener("vite:preloadError", reportAssetFailure);

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
	<StrictMode>
		<ErrorBoundary>
			<Provider store={store}>
				<App />
			</Provider>
		</ErrorBoundary>
	</StrictMode>,
);
