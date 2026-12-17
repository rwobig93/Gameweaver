import { fileURLToPath } from "node:url";
import babel from "@rolldown/plugin-babel";
import react, { reactCompilerPreset } from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
	plugins: [react(), babel({ presets: [reactCompilerPreset()] })],
	resolve: {
		alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) },
	},
	server: {
		proxy: {
			"/api/ws": { target: "ws://127.0.0.1:8080", ws: true },
			"/api": { target: "http://127.0.0.1:8080" },
		},
	},
	build: {
		outDir: "dist",
		assetsDir: "assets",
	},
});
