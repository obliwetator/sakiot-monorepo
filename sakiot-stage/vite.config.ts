import { fileURLToPath } from "node:url";
import babel from "@rolldown/plugin-babel";
import react, { reactCompilerPreset } from "@vitejs/plugin-react";
import type { PluginOptions as ReactCompilerOptions } from "babel-plugin-react-compiler";
import { visualizer } from "rollup-plugin-visualizer";
import { defineConfig, loadEnv, type Plugin } from "vite";

const monorepoRoot = fileURLToPath(new URL("..", import.meta.url));

// By default the React Compiler silently leaves a component it cannot prove
// safe uncompiled. Fail the build, and show the dev overlay, instead when
// code breaks the Rules of React (reading refs during render, mutating props
// or state) or defeats existing memoization. Syntax the compiler does not
// support yet, such as try/finally, still just skips that function.
// plugin-react's type lists only some options; the preset passes all of
// them through.
const reactCompilerOptions: ReactCompilerOptions = {
	panicThreshold: "critical_errors",
};

// The bundle visualizer writes a ~1 MB module graph. It is a debugging tool,
// not a product asset, so it stays out of `dist/` unless explicitly requested
// with `bun run analyze`; the publish script also refuses to ship it.
const analyzeBundle = process.env.ANALYZE === "1";

const bundleBuiltAt = new Date().toISOString();
const releaseTag = process.env.SAKIOT_RELEASE_TAG ?? "development";
const commitSha = process.env.SAKIOT_COMMIT_SHA ?? "unknown";
const bundleVersion =
	process.env.SAKIOT_BUNDLE_VERSION ??
	`${releaseTag}-${commitSha}-${Date.now()}`;

function bundleVersionPlugin(): Plugin {
	return {
		name: "bundle-version",
		apply: "build",
		generateBundle() {
			this.emitFile({
				type: "asset",
				fileName: "version.json",
				source: `${JSON.stringify(
					{
						version: bundleVersion,
						releaseTag,
						commitSha,
						builtAt: bundleBuiltAt,
					},
					null,
					2,
				)}\n`,
			});
		},
	};
}

// https://vitejs.dev/config/
export default defineConfig(({ command, mode }) => {
	// The bundle refuses to start without an API origin (src/app/authedFetch.ts);
	// surface a missing VITE_API_URL at build time instead of on first page load.
	if (
		command === "build" &&
		!process.env.VITE_API_URL &&
		!loadEnv(mode, "..", "VITE_").VITE_API_URL
	) {
		throw new Error(
			"VITE_API_URL is not set (env file or environment); refusing to build a bundle without an API origin.",
		);
	}
	return {
		envDir: "..",
		define: {
			__BUNDLE_VERSION__: JSON.stringify(bundleVersion),
		},
		plugins: [
			bundleVersionPlugin(),
			react(),
			// plugin-react v6 transforms JSX with oxc and no longer accepts a
			// `babel` option, so the React Compiler runs as its own preset.
			babel({ presets: [reactCompilerPreset(reactCompilerOptions)] }),
			...(analyzeBundle
				? [
						visualizer({
							filename: "dist/stats.html",
							gzipSize: true,
							brotliSize: true,
						}),
					]
				: []),
		],
		server: {
			port: 8081,
			fs: {
				// The generated shared-DSP package is a sibling of sakiot-stage.
				allow: [monorepoRoot],
			},
		},
		build: {
			rolldownOptions: {
				output: {
					codeSplitting: {
						groups: [
							{
								name: "react",
								test: /node_modules\/(react|react-dom|react-router|react-router-dom|scheduler)\//,
							},
							{
								name: "redux",
								test: /node_modules\/(@reduxjs\/toolkit|react-redux|redux|reselect|immer)\//,
							},
							// Otherwise it lands in a shared chunk named after whichever
							// app module rolldown met first.
							{
								name: "react-aria",
								test: /node_modules\/(react-aria|react-aria-components|react-stately|@react-aria|@react-stately|@react-types|@internationalized|@swc\/helpers)\//,
							},
						],
					},
				},
			},
		},
	};
});
