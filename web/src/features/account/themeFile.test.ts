import { describe, expect, it } from "vitest";
import { Contrast, ThemeFile } from "./themeFile";

describe("ThemeFile", () => {
	const theme = ThemeFile.blank("Night shift");

	it("round-trips an exported theme", () => {
		const text = JSON.stringify(ThemeFile.export(theme));
		expect(ThemeFile.parse(text)).toEqual({ ok: true, theme });
	});

	it("rejects a colour that is not #RRGGBB", () => {
		for (const bad of ["red;}", "#12345", "#12345g", "url(x)", "#fff", ""]) {
			const text = JSON.stringify({ ...ThemeFile.export(theme), theme: { ...theme, primary: bad } });
			expect(ThemeFile.parse(text).ok, bad).toBe(false);
		}
	});

	it("rejects other kinds, versions and malformed input", () => {
		const doc = ThemeFile.export(theme);
		expect(ThemeFile.parse(JSON.stringify({ ...doc, kind: "other" })).ok).toBe(false);
		expect(ThemeFile.parse(JSON.stringify({ ...doc, schema_version: 2 })).ok).toBe(false);
		expect(ThemeFile.parse("{").ok).toBe(false);
		expect(ThemeFile.parse("null").ok).toBe(false);
		expect(ThemeFile.parse(" ".repeat(20_000)).ok).toBe(false);
	});

	it("keeps only known fields and lowercases colours", () => {
		const text = JSON.stringify({ ...ThemeFile.export(theme), theme: { ...theme, primary: "#AABBCC", extra: "<script>" } });
		const result = ThemeFile.parse(text);
		expect(result).toMatchObject({ ok: true, theme: { primary: "#aabbcc" } });
		expect(JSON.stringify(result)).not.toContain("script");
	});

	it("needs a name", () => {
		expect(ThemeFile.parse(JSON.stringify({ ...ThemeFile.export(theme), theme: { ...theme, name: "  " } })).ok).toBe(false);
	});
});

describe("Contrast", () => {
	it("measures black on white as 21:1", () => {
		expect(Contrast.ratio("#000000", "#ffffff")).toBeCloseTo(21, 0);
	});

	it("warns only for pairs below 4.5:1", () => {
		const theme = ThemeFile.blank("Low");
		expect(
			Contrast.warnings({
				...theme,
				primary: "#ffffff",
				secondary: "#ffffff",
				background: "#000000",
				surface: "#000000",
				title_bar: "#000000",
				nav_bar: "#000000",
			}),
		).toEqual([]);
		expect(Contrast.warnings({ ...theme, primary: "#222222", background: "#202020" }).length).toBeGreaterThan(0);
	});
});
