import { defineConfig } from "@playwright/test";

/** The a11y project needs a real gw-server on a fresh data directory; `scripts/e2e-smoke.sh` starts one and sets these. */
const a11yUrl = process.env.GW_SMOKE_URL;

export default defineConfig({
	testDir: "./e2e",
	testIgnore: ["**/smoke-*.spec.ts", "**/a11y.spec.ts"],
	outputDir: "../temp/playwright",
	// The dev server compiles a route on its first visit, which takes seconds when several workers start together
	timeout: 60_000,
	expect: { timeout: 15_000 },
	use: { baseURL: "http://127.0.0.1:5173" },
	projects: a11yUrl
		? [
				{
					name: "a11y",
					testIgnore: [],
					testMatch: "**/a11y.spec.ts",
					workers: 1,
					timeout: 60_000,
					use: { baseURL: a11yUrl },
				},
			]
		: undefined,
	webServer: a11yUrl
		? undefined
		: [
				{
					command: "pnpm dev --host 127.0.0.1 --port 5173 --strictPort",
					url: "http://127.0.0.1:5173/__style",
					reuseExistingServer: true,
				},
				{
					command: "pnpm exec vite build -c e2e/csp/vite.config.ts && pnpm exec vite preview -c e2e/csp/vite.config.ts",
					url: "http://127.0.0.1:4173/",
					reuseExistingServer: true,
					timeout: 120_000,
				},
			],
});
