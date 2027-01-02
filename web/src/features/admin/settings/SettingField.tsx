import { FilterItem, type FilterText } from "@/components/filter";
import { Alert, Button, PasswordField, Select, Switch, Text, TextArea, TextField } from "@/components/ui";
import classes from "../Admin.module.css";
import { optionName, settingName } from "../labels";
import { kindOf, type SettingEntry } from "./api";

export interface SettingFieldProps {
	entry: SettingEntry;
	/** The value being edited; `undefined` while the stored value is untouched. */
	draft: unknown;
	error?: string | undefined;
	onChange: (key: string, value: unknown) => void;
}

function describe(entry: SettingEntry): string {
	const notes = [/[.!?]$/.test(entry.description) ? entry.description : `${entry.description}.`];
	if (entry.key === "catalog.overwrite_edited") {
		notes.push("The edits of such a game move to a shared profile, which its servers without one get.");
	}
	if (entry.restart_required) {
		notes.push("Applies after the server restarts.");
	}
	if (entry.read_only_reason) {
		notes.push(`Read-only: ${entry.read_only_reason}.`);
	}
	return notes.join(" ");
}

/** What the page filter finds the field by: what it shows, and its value unless the setting is sensitive. */
function searchTerms(entry: SettingEntry, value: unknown): FilterText {
	const shown = (item: unknown): FilterText => {
		if (typeof item === "boolean") {
			return item ? "on" : "off";
		}
		if (Array.isArray(item)) {
			return item.map(shown);
		}
		if (typeof item === "string") {
			return [item, optionName(entry.key, item)];
		}
		return typeof item === "number" ? item : item ? JSON.stringify(item) : null;
	};
	return [settingName(entry.key), entry.key, describe(entry), entry.sensitive ? null : shown(value)];
}

function listText(value: unknown): string {
	return Array.isArray(value) ? value.join("\n") : "";
}

function parseList(text: string): string[] {
	return text
		.split("\n")
		.map((line) => line.trim())
		.filter((line) => line !== "");
}

/** One generated control per setting kind; environment-forced and permission-locked settings are disabled with the reason. */
export function SettingField({ entry, draft, error, onChange }: SettingFieldProps) {
	const kind = kindOf(entry);
	const edited = draft !== undefined;
	const value = edited ? draft : entry.value;
	const disabled = entry.read_only;
	const label = settingName(entry.key);
	const hinted = (text: string) => (
		<>
			{text}
			<span className={classes.key}>{entry.key}</span>
		</>
	);
	const hint = hinted(describe(entry));
	const common = { label, hint, error, disabled, name: entry.key };
	const canReset = !disabled && entry.source === "stored" && draft !== null;

	const control = (() => {
		switch (kind.type) {
			case "bool":
				return (
					<>
						<Switch label={label} checked={value === true} disabled={disabled} onCheckedChange={(checked) => onChange(entry.key, checked)} />
						<Text tone="muted" size="sm">
							{hint}
						</Text>
						{error ? <Alert tone="error">{error}</Alert> : null}
					</>
				);
			case "enum":
				return (
					<Select
						label={label}
						showLabel
						hint={hint}
						error={error}
						options={kind.values.map((option) => ({ value: option, label: optionName(entry.key, option) }))}
						value={typeof value === "string" ? value : ""}
						disabled={disabled}
						onValueChange={(next) => onChange(entry.key, next)}
					/>
				);
			case "int":
			case "duration": {
				const [min, max] = kind.type === "int" ? [kind.min, kind.max] : [kind.min_secs, kind.max_secs];
				return (
					<TextField
						{...common}
						type="number"
						inputMode="numeric"
						min={min}
						max={max}
						autoComplete="off"
						value={value === null || value === undefined ? "" : String(value)}
						onChange={(event) => {
							const text = event.target.value;
							onChange(entry.key, text.trim() === "" || !Number.isFinite(Number(text)) ? text : Number(text));
						}}
					/>
				);
			}
			case "list":
				return (
					<TextArea
						label={label}
						hint={hinted(`${describe(entry)} One entry per line.`)}
						error={error}
						mono
						spellCheck={false}
						autoComplete="off"
						disabled={disabled}
						value={edited ? listText(draft) : listText(entry.value)}
						onChange={(event) => onChange(entry.key, parseList(event.target.value))}
					/>
				);
			case "string":
				if (entry.sensitive) {
					return (
						<PasswordField
							{...common}
							autoComplete="new-password"
							hint={hinted(`${describe(entry)} ${entry.value ? "A value is saved; leave empty to keep it." : "No value is saved."}`)}
							value={typeof draft === "string" ? draft : ""}
							onValueChange={(next) => onChange(entry.key, next === "" ? undefined : next)}
						/>
					);
				}
				return (
					<TextField
						{...common}
						maxLength={kind.max_len}
						autoComplete="off"
						value={typeof value === "string" ? value : ""}
						onChange={(event) => onChange(entry.key, event.target.value)}
					/>
				);
			case "time_of_day":
				return (
					<TextField
						{...common}
						placeholder="HH:MM"
						autoComplete="off"
						value={typeof value === "string" ? value : ""}
						onChange={(event) => onChange(entry.key, event.target.value)}
					/>
				);
			default:
				return <TextField {...common} readOnly disabled value={JSON.stringify(entry.value)} />;
		}
	})();

	return (
		<FilterItem
			className={`${classes.block} ${kind.type === "bool" ? "" : classes.stretch}`}
			terms={searchTerms(entry, value)}
			changed={edited}
			error={error !== undefined}
		>
			{control}
			{canReset ? (
				<div>
					<Button intent="neutral" variant="text" onClick={() => onChange(entry.key, null)} aria-label={`Restore the default of ${label}`}>
						Restore default
					</Button>
				</div>
			) : null}
			{draft === null ? (
				<Text tone="muted" size="sm">
					The default will be restored when you save.
				</Text>
			) : null}
		</FilterItem>
	);
}
