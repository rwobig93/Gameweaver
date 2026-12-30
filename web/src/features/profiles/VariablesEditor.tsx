import { Section, Stack } from "@/components/layout";
import { Button, Select, Text, TextField } from "@/components/ui";
import type { Overlay, ResolvedVariable } from "./definition";

export interface VariablesEditorProps {
	variables: Readonly<Record<string, ResolvedVariable>> | undefined;
	overlay: Overlay | null;
	readOnly?: boolean;
	/** Heading level of the section; 2 when nothing but the page title is above it. */
	level?: 2 | 3;
	/** `null` drops the own value. */
	onChange: (name: string, value: string | null) => void;
}

/** The server checks the same rule. */
const VALUE = /^[A-Za-z0-9](?:[A-Za-z0-9_. -]{0,62}[A-Za-z0-9])?$/;

/** The values the game lets the user choose, such as the map. Shows nothing when there are none. */
export function VariablesEditor({ variables = {}, overlay, readOnly = false, level = 3, onChange }: VariablesEditorProps) {
	const entries = Object.entries(variables);
	if (entries.length === 0) {
		return null;
	}
	return (
		<Section title="Game options" level={level}>
			<Stack gap="sm">
				{entries.map(([name, { spec, value }]) => {
					const own = overlay?.variables?.[name];
					const shown = own ?? value;
					const label = spec.label ?? name;
					const hint = [spec.help, `Default: ${spec.default}`].filter(Boolean).join(". ");
					return (
						<div key={name}>
							{spec.choices?.length ? (
								<Select
									label={label}
									showLabel
									hint={hint}
									value={shown}
									disabled={readOnly}
									options={spec.choices.map((choice) => ({ value: choice, label: choice }))}
									onValueChange={(next) => onChange(name, next)}
								/>
							) : (
								<TextField
									label={label}
									hint={hint}
									value={shown}
									readOnly={readOnly}
									autoComplete="off"
									spellCheck={false}
									error={VALUE.test(shown) ? undefined : "Up to 64 letters, digits, spaces, _ - and ., with a letter or digit at both ends"}
									onChange={(event) => onChange(name, event.target.value)}
								/>
							)}
							{own !== undefined && !readOnly ? (
								<Button intent="neutral" aria-label={`Reset ${label} to the inherited value`} onClick={() => onChange(name, null)}>
									Reset to inherited
								</Button>
							) : null}
						</div>
					);
				})}
				{readOnly ? null : (
					<Text tone="muted" size="sm">
						A change applies when the server starts next
					</Text>
				)}
			</Stack>
		</Section>
	);
}
