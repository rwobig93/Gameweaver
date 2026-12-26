import { defineConfig } from "@playwright/test";

/** The docs-screenshots project needs a gw-server seeded by `gw-server demo seed`; `scripts/screenshots.sh` starts it and sets this. */
const serverUrl = process.env.GW_SMOKE_URL;
/** The visual baselines only match the CI browser image; `scripts/ci/test-ui.sh` runs there and sets this. */
const visual = process.env.GW_VISUAL === "1";

const DEV_SERVER = {
	command: "pnpm dev --host 127.0.0.1 --port 5173 --strictPort",
	url: "http://127.0.0.1:5173/__style",
	reuseExistingServer: true,
	timeout: 120_000,
};

// The image run builds once and serves the bundle: it is what ships, and pages load far faster than from the dev server
const BUILT_APP = {
	command: "pnpm exec vite build && pnpm exec vite preview --host 127.0.0.1 --port 5173 --strictPort",
	url: "http://127.0.0.1:5173/",
	reuseExistingServer: false,
	timeout: 180_000,
};

const CSP_SERVER = {
	command: "pnpm exec vite build -c e2e/csp/vite.config.ts && pnpm exec vite preview -c e2e/csp/vite.config.ts",
	url: "http://127.0.0.1:4173/",
	reuseExistingServer: true,
	timeout: 120_000,
};

export default defineConfig({
	testDir: "./e2e",
	outputDir: "../temp/playwright",
	snapshotPathTemplate: "{testDir}/visual/{arg}{ext}",
	// The dev server compiles a route on its first visit, which takes seconds when several workers start together
	timeout: 60_000,
	expect: { timeout: 15_000 },
	use: { baseURL: "http://127.0.0.1:5173" },
	projects: serverUrl
		? [
				{
					name: "docs-screenshots",
					testMatch: "**/docs-screenshots.spec.ts",
					workers: 1,
					timeout: 120_000,
					use: {
						actionTimeout: 15_000,
						baseURL: serverUrl,
						viewport: { width: 1440, height: 900 },
						reducedMotion: "reduce",
						colorScheme: "dark",
						deviceScaleFactor: 1,
					},
				},
			]
		: [
				{ name: "mocked", testIgnore: ["**/smoke-*.spec.ts", "**/a11y.spec.ts", "**/visual.spec.ts", "**/docs-screenshots.spec.ts"] },
				{
					name: "a11y",
					testMatch: "**/a11y.spec.ts",
					fullyParallel: true,
					// The animated background would keep a core busy per browser without changing what axe reads
					use: { reducedMotion: "reduce" as const },
				},
				...(visual
					? [
							{
								name: "visual",
								testMatch: "**/visual.spec.ts",
								fullyParallel: true,
								use: {
									reducedMotion: "reduce" as const,
									colorScheme: "dark" as const,
									deviceScaleFactor: 1,
									locale: "en-US",
									timezoneId: "UTC",
								},
							},
						]
					: []),
			],
	webServer: serverUrl ? undefined : visual ? [BUILT_APP] : [DEV_SERVER, CSP_SERVER],
});
