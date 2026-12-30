import type { components } from "@/lib/api/gen/schema";

export type TextRule = components["schemas"]["TextRuleView"];

/** Why the game does not take `text`, or `null`. The server checks the same rule. */
export function textRuleIssue(rule: TextRule | null | undefined, text: string): string | null {
	if (!rule) {
		return null;
	}
	const characters = [...text];
	const { max_length: max, letters_digits_and: only, without } = rule;
	const allowed =
		(max === null || characters.length <= max) &&
		characters.every((c) => (only === null || /[A-Za-z0-9]/.test(c) || only.includes(c)) && !without?.includes(c));
	return allowed ? null : `The game takes ${rule.text}`;
}
