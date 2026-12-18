import { passwordStrength } from "./passwordStrength";

describe("passwordStrength", () => {
	it.each([
		["", "empty", false],
		["short", "short", false],
		["a".repeat(12), "ok", true],
		["a".repeat(16), "strong", true],
		["a".repeat(129), "long", false],
	] as const)("rates %s characters as %s", (password, level, acceptable) => {
		const result = passwordStrength(password);
		expect(result.level).toBe(level);
		expect(result.acceptable).toBe(acceptable);
	});

	it("sets no composition rules: a long lowercase phrase is strong", () => {
		expect(passwordStrength("correct horse battery staple").level).toBe("strong");
	});

	it("counts characters, not UTF-16 units", () => {
		expect(passwordStrength("😀".repeat(12)).acceptable).toBe(true);
	});
});
