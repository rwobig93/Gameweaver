import { Section, Stack } from "@/components/layout";
import { FormRow, TextField } from "@/components/ui";
import type { Definition, OsName } from "./definition";

const SYSTEMS: { os: OsName; label: string }[] = [
	{ os: "windows", label: "Windows" },
	{ os: "linux", label: "Linux" },
];

export interface InstallSettingsProps {
	definition: Definition;
	/** Only Steam games install from a branch. */
	steam: boolean;
	/** Server messages by document location, such as `profile_folder.linux`. */
	errors: ReadonlyMap<string, string>;
	onChange: (field: "profile_folder" | "steam_branch", os: OsName, text: string) => void;
	readOnly?: boolean;
}

/** The profile folder of the game and, for Steam games, the branch servers are installed from. */
export function InstallSettings({ definition, steam, errors, onChange, readOnly = false }: InstallSettingsProps) {
	const row = (field: "profile_folder" | "steam_branch", name: string, hint: string) => (
		<FormRow>
			{SYSTEMS.map(({ os, label }) => (
				<TextField
					key={os}
					label={`${name} on ${label}`}
					hint={hint}
					spellCheck={false}
					disabled={readOnly}
					value={definition[field]?.[os] ?? ""}
					error={errors.get(`${field}.${os}`)}
					onChange={(event) => onChange(field, os, event.target.value)}
				/>
			))}
		</FormRow>
	);
	return (
		<Section title={steam ? "Profile folder and Steam branch" : "Profile folder"}>
			<Stack>
				{row("profile_folder", "Profile folder", "Optional folder inside the server folder that holds the game's user profile")}
				{steam ? row("steam_branch", "Steam branch", "Optional public branch; empty installs the default branch") : null}
			</Stack>
		</Section>
	);
}
