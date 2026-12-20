import type { SettingEntry } from "../settings/api";

/** The step-up operation groups, in the order the page lists them; the keys are `auth.stepup.<group>` settings. */
export const STEPUP_GROUPS: readonly { key: string; title: string; covers: string }[] = [
	{ key: "auth.stepup.updates", title: "Updates", covers: "Applying and rolling back updates, and changing the update settings." },
	{
		key: "auth.stepup.users_roles",
		title: "Users and roles",
		covers: "Creating and changing accounts, roles, role assignments and grants, resetting passwords and MFA.",
	},
	{ key: "auth.stepup.tokens", title: "API tokens", covers: "Creating API tokens, including tokens of service accounts." },
	{ key: "auth.stepup.secrets", title: "Stored secrets", covers: "Steam accounts, email server credentials and sign-in providers." },
	{ key: "auth.stepup.hosts", title: "Hosts", covers: "Enrolling and removing hosts." },
];

/** The step-up settings of a listing, in page order. */
export function stepUpEntries(entries: readonly SettingEntry[]): { group: (typeof STEPUP_GROUPS)[number]; entry: SettingEntry }[] {
	return STEPUP_GROUPS.flatMap((group) => {
		const entry = entries.find((candidate) => candidate.key === group.key);
		return entry ? [{ group, entry }] : [];
	});
}
