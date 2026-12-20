/** Only links the server took from a verified manifest are shown, and only over http(s). */
export function safeNotesUrl(url: string | null | undefined): string | null {
	if (!url) {
		return null;
	}
	try {
		const parsed = new URL(url);
		return parsed.protocol === "https:" || parsed.protocol === "http:" ? parsed.href : null;
	} catch {
		return null;
	}
}

/** Link to the release notes of an update target, opened in a new tab; nothing when there is none. */
export function ReleaseNotesLink({ url, version }: { url: string | null | undefined; version?: string | null }) {
	const href = safeNotesUrl(url);
	if (!href) {
		return null;
	}
	return (
		<p>
			<a
				href={href}
				target="_blank"
				rel="noopener noreferrer"
				aria-label={version ? `Release notes for ${version} (opens in a new tab)` : "Release notes (opens in a new tab)"}
			>
				Release notes
			</a>
		</p>
	);
}
