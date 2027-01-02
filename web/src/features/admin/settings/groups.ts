import type { SettingEntry, SettingsListing } from "./api";

export interface SettingSection {
	id: string;
	title: string;
	entries: SettingEntry[];
}

/** Settings that can lock people out or open the server to more of the network; shown apart, each behind a confirmation. */
export const DANGER_KEYS: readonly string[] = ["auth.sso_only", "auth.registration_enabled", "net.allowed_private_hosts", "security.ip_rules.enabled"];

/** Edited on their own pages or as banners, so the generic form skips them. */
const SKIPPED_GROUPS: readonly string[] = ["smtp"];
export const BANNER_KEYS: readonly string[] = ["ui.banner_top", "ui.banner_bottom"];
/** The settings of the game catalog, in the order of their section, which also shows its state. */
export const GAME_CATALOG_KEYS: readonly string[] = [
	"catalog.source",
	"catalog.auto_add",
	"catalog.details_source",
	"catalog.custom_url",
	"catalog.custom_branch",
	"catalog.custom_minisign_pubkey",
	"catalog.custom_unsigned_url",
	"catalog.overwrite_edited",
];
const RETENTION_KEYS: readonly string[] = ["commands.retention_days", "metrics.host_retention_days", "metrics.server_retention_days"];

const SECTIONS: readonly { id: string; title: string; groups: readonly string[] }[] = [
	{ id: "general", title: "General", groups: ["ui", "ports", "profiles"] },
	{ id: "authentication", title: "Authentication", groups: ["auth"] },
	{ id: "catalog", title: "Catalog", groups: ["catalog", "steam"] },
	{ id: "files", title: "Files", groups: ["files"] },
	{ id: "jobs", title: "Jobs", groups: ["jobs", "commands"] },
	{ id: "updates", title: "Updates", groups: ["updates"] },
	{ id: "network", title: "Network", groups: ["net"] },
	{ id: "security", title: "Security", groups: ["security"] },
];

const RETENTION: SettingSection = { id: "retention", title: "Data retention", entries: [] };

/** Orders the listing into the sections of the settings page; anything unmatched lands in "Other". */
export function buildSections(listing: SettingsListing): {
	sections: SettingSection[];
	danger: SettingEntry[];
	banners: SettingEntry[];
	gameCatalog: SettingEntry[];
} {
	const all = listing.groups.flatMap((group) => group.settings);
	const danger = DANGER_KEYS.map((key) => all.find((entry) => entry.key === key)).filter((entry): entry is SettingEntry => entry !== undefined);
	const banners = BANNER_KEYS.map((key) => all.find((entry) => entry.key === key)).filter((entry): entry is SettingEntry => entry !== undefined);
	const gameCatalog = GAME_CATALOG_KEYS.map((key) => all.find((entry) => entry.key === key)).filter((entry): entry is SettingEntry => entry !== undefined);
	const hidden = new Set([...DANGER_KEYS, ...BANNER_KEYS, ...GAME_CATALOG_KEYS]);
	const rest = all.filter((entry) => !hidden.has(entry.key) && !SKIPPED_GROUPS.includes(entry.group));

	const sections: SettingSection[] = SECTIONS.map(({ id, title }) => ({ id, title, entries: [] }));
	const retention: SettingSection = { ...RETENTION, entries: [] };
	const other: SettingSection = { id: "other", title: "Other", entries: [] };
	for (const entry of rest) {
		if (RETENTION_KEYS.includes(entry.key)) {
			retention.entries.push(entry);
			continue;
		}
		const index = SECTIONS.findIndex((section) => section.groups.includes(entry.group));
		(sections[index] ?? other).entries.push(entry);
	}
	return { sections: [...sections, retention, other].filter((section) => section.entries.length > 0), danger, banners, gameCatalog };
}
