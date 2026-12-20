export const DISPLAY_NAME_MAX = 64;

/** Mirrors the server's check of a display name; returns the message or null when the name is acceptable. */
export function displayNameProblem(value: string): string | null {
	const name = value.trim();
	if (name === "") {
		return "Enter a name";
	}
	if ([...name].length > DISPLAY_NAME_MAX) {
		return `Use at most ${DISPLAY_NAME_MAX} characters`;
	}
	// biome-ignore lint/suspicious/noControlCharactersInRegex: control characters are what this refuses
	if (/[\u0000-\u001f\u007f-\u009f]/.test(name)) {
		return "Use letters, digits, punctuation and spaces only";
	}
	return null;
}
