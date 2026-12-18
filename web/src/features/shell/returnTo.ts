const MAX_RETURN_TO = 2048;

/** Same-origin relative path the sign-in page may send the browser back to; anything else becomes `/`. */
export function cleanReturnTo(raw: unknown): string {
	if (typeof raw !== "string") {
		return "/";
	}
	const path = raw.trim();
	// Control characters and whitespace cover tabs and newlines that browsers strip from URLs
	// biome-ignore lint/suspicious/noControlCharactersInRegex: matching control characters is the point
	const unsafeCharacters = /[\\\u0000- \u007f]/;
	const safe = path.startsWith("/") && !path.startsWith("//") && path.length <= MAX_RETURN_TO && !unsafeCharacters.test(path) && !path.startsWith("/api/");
	return safe ? path : "/";
}
