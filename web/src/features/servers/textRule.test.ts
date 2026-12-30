import { describe, expect, it } from "vitest";
import { type TextRule, textRuleIssue } from "./textRule";

const rule = (part: Partial<TextRule>): TextRule => ({ max_length: null, letters_digits_and: null, without: null, text: "the rule", ...part });

describe("textRuleIssue", () => {
	it("follows the length and the characters of the game", () => {
		expect(textRuleIssue(null, "anything; goes")).toBeNull();
		for (const [part, good, bad] of [
			[{ max_length: 3 }, "\u00e4\u00f6\u{1f600}", "abcd"],
			[{ letters_digits_and: "" }, "Alpha1", "Alpha 1"],
			[{ letters_digits_and: " _" }, "Alpha_1 b", "\u00e4"],
			[{ without: "-+;" }, "Alpha 1", "a+b"],
		] as const) {
			expect(textRuleIssue(rule(part), good)).toBeNull();
			expect(textRuleIssue(rule(part), bad)).toBe("The game takes the rule");
		}
	});
});
