import { SYSTEM_NAMES, SYSTEMS } from "@/components/status";
import { CheckboxGroup } from "@/components/ui";

/** Shown when a game is left without a system; the server refuses that too. */
export const SYSTEM_REQUIRED = "Choose at least one system";

export interface SystemsFieldProps {
	linux: boolean;
	windows: boolean;
	onChange: (systems: { linux: boolean; windows: boolean }) => void;
	error?: string | undefined;
}

/** The operating systems of a game, in the create and edit forms. */
export function SystemsField({ linux, windows, onChange, error }: SystemsFieldProps) {
	return (
		<CheckboxGroup
			label="Runs on"
			hint="At least one system"
			error={error}
			options={SYSTEMS.map((system) => ({ value: system, label: SYSTEM_NAMES[system] }))}
			value={SYSTEMS.filter((system) => (system === "linux" ? linux : windows))}
			onChange={(chosen) => onChange({ linux: chosen.includes("linux"), windows: chosen.includes("windows") })}
		/>
	);
}
