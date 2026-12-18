import axe from "axe-core";

/** Runs axe on a rendered subtree and returns the violation summaries; colour contrast needs real layout and landmarks are a page-level concern. */
export async function axeViolations(container: Element = document.body): Promise<string[]> {
	const result = await axe.run(container, { rules: { "color-contrast": { enabled: false }, region: { enabled: false } } });
	return result.violations.map((violation) => `${violation.id}: ${violation.help}`);
}
