import { defineConfig } from "@playwright/test";

export default defineConfig({
	testDir: "./e2e",
	testIgnore: "**/smoke-*.spec.ts",
	outputDir: "../temp/playwright",
	use: { baseURL: "http://127.0.0.1:5173" },
	webServer: [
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
