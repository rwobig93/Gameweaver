/** The provider URL to navigate to, or `null` when it is not an https URL; the server's redirect is never followed to another scheme. */
export function safeProviderUrl(raw: string): string | null {
	try {
		const url = new URL(raw);
		return url.protocol === "https:" ? url.href : null;
	} catch {
		return null;
	}
}
