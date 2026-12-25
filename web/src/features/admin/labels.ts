/** Words of keys that are not written as ordinary words. */
const WORDS: Readonly<Record<string, string>> = {
	api: "API",
	id: "ID",
	ip: "IP",
	mfa: "MFA",
	smtp: "SMTP",
	sso: "SSO",
	steam: "Steam",
	stepup: "step-up",
	url: "URL",
	woven: "Woven",
};

/** Setting groups whose name the section heading or the rest of the key already says. */
const IMPLIED_GROUPS: readonly string[] = ["auth", "catalogue", "files", "jobs", "net", "security", "ui", "updates"];

function sentence(parts: readonly string[]): string {
	const text = parts
		.join("_")
		.split("_")
		.map((word) => WORDS[word] ?? word)
		.join(" ");
	return text.charAt(0).toUpperCase() + text.slice(1);
}

/** A readable name for a setting key; the key itself is shown beside it. */
export function settingName(key: string): string {
	const parts = key.split(".");
	return sentence(parts.length > 1 && IMPLIED_GROUPS.includes(parts[0] ?? "") ? parts.slice(1) : parts);
}

/** A readable name for a background job; the job name itself is shown beside it. */
export function jobName(name: string): string {
	return sentence(name.split("."));
}
