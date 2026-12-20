import { type ChangeEvent, useId, useState } from "react";
import { MdDownload, MdUpload } from "react-icons/md";
import { Button } from "@/components/ui";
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
	const inputId = useId();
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
		<section className={classes.section} aria-label="Import and export">
			<div className={classes.row}>
				<Button
					startIcon={<MdDownload aria-hidden="true" />}
					disabled={!current}
					onClick={() => current && downloadJson(THEME_FILE_NAME, ThemeFile.export(current))}
				>
					Export theme
				</Button>
				<label htmlFor={inputId} className={classes.muted}>
					<MdUpload aria-hidden="true" /> Import a theme file
				</label>
				<input id={inputId} type="file" accept="application/json,.json" onChange={(event) => void pick(event)} />
			</div>
			{error ? (
				<p role="alert" className={classes.error}>
					{error}
				</p>
			) : null}
			{candidate ? (
				<div className={classes.stack}>
					<p>
						Preview of <strong>{candidate.name}</strong>. Nothing changes until you use it and save.
					</p>
					<ThemePreview theme={candidate} />
					<div className={classes.row}>
						<Button
							variant="filled"
							onClick={() => {
								onImport(candidate);
								setCandidate(null);
							}}
						>
							Use in this slot
						</Button>
						<Button intent="secondary" onClick={() => setCandidate(null)}>
							Discard
						</Button>
					</div>
				</div>
			) : null}
		</section>
	);
}
