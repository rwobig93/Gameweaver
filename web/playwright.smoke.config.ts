import { defineConfig } from "@playwright/test";

/** Runs the specs that need a real gw-server; `just e2e-smoke` starts the server and sets the variables. */
export default defineConfig({
	testDir: "./e2e",
	testMatch: "**/smoke-*.spec.ts",
	outputDir: "../temp/playwright",
	workers: 1,
	// The debug server hashes passwords slowly, so sign-ins take seconds
	timeout: 60_000,
	expect: { timeout: 15_000 },
	use: { baseURL: process.env.GW_SMOKE_URL ?? "http://127.0.0.1:18080" },
});
