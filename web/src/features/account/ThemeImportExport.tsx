import { type ChangeEvent, useState } from "react";
import { MdDownload } from "react-icons/md";
import { Section, Stack } from "@/components/layout";
import { Alert, Button, FileInput, Text } from "@/components/ui";
import { downloadJson } from "@/lib/download";
import classes from "./Account.module.css";
import { ThemePreview } from "./ThemePreview";
import { type AccountTheme, MAX_THEME_FILE_BYTES, THEME_FILE_NAME, ThemeFile } from "./themeFile";

export interface ThemeImportExportProps {
	/** The theme in the open slot; export is offered when there is one. */
	current: AccountTheme | null;
	/** Puts the imported theme into the open slot; it is saved with the editor's Save button. */
	onImport: (theme: AccountTheme) => void;
}

/** Download the open theme as a file, or load one from a file and look at it before using it. */
export function ThemeImportExport({ current, onImport }: ThemeImportExportProps) {
	const [candidate, setCandidate] = useState<AccountTheme | null>(null);
	const [error, setError] = useState<string | null>(null);

	const pick = async (event: ChangeEvent<HTMLInputElement>): Promise<void> => {
		const file = event.target.files?.[0];
		event.target.value = "";
		setCandidate(null);
		setError(null);
		if (!file) {
			return;
		}
		if (file.size > MAX_THEME_FILE_BYTES) {
			setError("The file is too large to be a theme.");
			return;
		}
		const result = ThemeFile.parse(await file.text());
		if (result.ok) {
			setCandidate(result.theme);
		} else {
			setError(result.error);
		}
	};

	return (
		<Section title="Import and export" level={3}>
			<div className={classes.fields}>
				<FileInput label="Import a theme file" accept="application/json,.json" onChange={(event) => void pick(event)} />
			</div>
			<div>
				<Button
					intent="neutral"
					startIcon={<MdDownload aria-hidden="true" />}
					disabled={!current}
					onClick={() => current && downloadJson(THEME_FILE_NAME, ThemeFile.export(current))}
				>
					Export theme
				</Button>
			</div>
			{error ? <Alert tone="error">{error}</Alert> : null}
			{candidate ? (
				<Stack>
					<Text>
						Preview of <strong>{candidate.name}</strong>. Nothing changes until you use it and save.
					</Text>
					<ThemePreview theme={candidate} />
					<Stack direction="row" gap="sm">
						<Button
							onClick={() => {
								onImport(candidate);
								setCandidate(null);
							}}
						>
							Use in this slot
						</Button>
						<Button intent="neutral" onClick={() => setCandidate(null)}>
							Discard
						</Button>
					</Stack>
				</Stack>
			) : null}
		</Section>
	);
}
