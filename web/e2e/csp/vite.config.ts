import { fileURLToPath } from "node:url";
import babel from "@rolldown/plugin-babel";
import react, { reactCompilerPreset } from "@vitejs/plugin-react";
import { defineConfig } from "vite";
import { SERVER_POLICY } from "./policy";

export default defineConfig({
	root: fileURLToPath(new URL(".", import.meta.url)),
	plugins: [react(), babel({ presets: [reactCompilerPreset()] })],
	resolve: { alias: { "@": fileURLToPath(new URL("../../src", import.meta.url)) } },
	build: { outDir: fileURLToPath(new URL("../../../temp/csp-smoke", import.meta.url)), emptyOutDir: true },
	preview: { host: "127.0.0.1", port: 4173, strictPort: true, headers: { "Content-Security-Policy": SERVER_POLICY } },
});
