import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import babel from "@rolldown/plugin-babel";
import { tanstackRouter } from "@tanstack/router-plugin/vite";
import react, { reactCompilerPreset } from "@vitejs/plugin-react";
import { defineConfig, type Plugin } from "vite";

const BUILD_ID_PATTERN = /^[A-Za-z0-9._-]{1,64}$/;

/** `GW_BUILD_ID` when set and valid, otherwise the short commit hash, otherwise the build time. */
function resolveBuildId(): string {
	const fromEnv = process.env.GW_BUILD_ID?.trim();
	if (fromEnv && BUILD_ID_PATTERN.test(fromEnv)) {
		return fromEnv;
	}
	try {
		const commit = execFileSync("git", ["rev-parse", "--short=12", "HEAD"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
		if (BUILD_ID_PATTERN.test(commit)) {
			return commit;
		}
	} catch {
		// not a git checkout; fall through
	}
	return `t${Date.now().toString(36)}`;
}

/** Bakes the build id into the bundle and writes it to `build-id.txt`; the server compares the file with the bundle through `x-gw-build`. */
function buildId(id: string): Plugin {
	return {
		name: "gw-build-id",
		apply: "build",
		config: () => ({ define: { "import.meta.env.VITE_GW_BUILD_ID": JSON.stringify(id) } }),
		generateBundle() {
			this.emitFile({ type: "asset", fileName: "build-id.txt", source: `${id}\n` });
		},
	};
}

export default defineConfig({
	plugins: [tanstackRouter({ target: "react", autoCodeSplitting: true }), react(), babel({ presets: [reactCompilerPreset()] }), buildId(resolveBuildId())],
	resolve: {
		alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) },
	},
	server: {
		proxy: {
			"/api/ws": { target: "ws://127.0.0.1:7080", ws: true },
			"/api": { target: "http://127.0.0.1:7080" },
		},
	},
	build: {
		outDir: "dist",
		assetsDir: "assets",
	},
});
