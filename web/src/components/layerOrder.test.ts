import { readFileSync } from "node:fs";
import { resolve } from "node:path";

/** Source without comments, so only statements are compared. */
function statements(path: string): string {
	const source = readFileSync(resolve(process.cwd(), path), "utf8");
	return source.replace(/\/\*[\s\S]*?\*\//g, "").replace(/^\s*\/\/.*$/gm, "");
}

// The first statement naming the layers fixes their order, so a component stylesheet loaded earlier would rank lowest
describe("cascade layer order", () => {
	it("loads the global styles before any other import of the entry point", () => {
		const first = /^\s*import\s[^;]*;/m.exec(statements("src/main.tsx"))?.[0].trim();
		expect(first).toBe('import "@/styles/index.css";');
	});

	it("imports the layer order first in the global styles", () => {
		expect(statements("src/styles/index.css").trim().split("\n")[0]).toBe('@import "./layers.css";');
	});

	it("declares components above the base and effect layers", () => {
		expect(statements("src/styles/layers.css").trim()).toBe("@layer tokens, themes, base, background, animations, effects, components, reduced-motion;");
	});
});
