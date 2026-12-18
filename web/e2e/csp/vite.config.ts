import { fileURLToPath } from "node:url";
import babel from "@rolldown/plugin-babel";
import react, { reactCompilerPreset } from "@vitejs/plugin-react";
import { defineConfig } from "vite";

/** Mirrors `content_security_policy` in crates/gw-server/src/http/headers.rs. */
const CSP =
	"default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'; object-src 'none'";

export default defineConfig({
	root: fileURLToPath(new URL(".", import.meta.url)),
	plugins: [react(), babel({ presets: [reactCompilerPreset()] })],
	resolve: { alias: { "@": fileURLToPath(new URL("../../src", import.meta.url)) } },
	build: { outDir: fileURLToPath(new URL("../../../temp/csp-smoke", import.meta.url)), emptyOutDir: true },
	preview: { host: "127.0.0.1", port: 4173, strictPort: true, headers: { "Content-Security-Policy": CSP } },
});
