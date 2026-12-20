import { SafeRichText } from "@/components/safe";
import { Field, Select, Switch } from "@/components/ui";
import type { SettingEntry } from "./api";
import { type BannerLevel, type BannerValue, LEVELS, MAX_MARKDOWN_BYTES, readBanner } from "./bannerValue";
import classes from "./Settings.module.css";

export interface BannerEditorProps {
	entry: SettingEntry;
	title: string;
	draft: unknown;
	error?: string | undefined;
	onChange: (key: string, value: BannerValue) => void;
}

const LEVEL_OPTIONS = LEVELS.map((level) => ({ value: level, label: level.charAt(0).toUpperCase() + level.slice(1) }));

function byteLength(text: string): number {
	return new TextEncoder().encode(text).length;
}

/** Edits one banner: shown or not, how prominent, and its markdown with a sanitised preview. */
export function BannerEditor({ entry, title, draft, error, onChange }: BannerEditorProps) {
	const banner = readBanner(draft !== undefined ? draft : entry.value);
	const disabled = entry.read_only;
	const bytes = byteLength(banner.markdown);
	const set = (patch: Partial<BannerValue>): void => onChange(entry.key, { ...banner, ...patch });

	return (
		<fieldset className={classes.banner} disabled={disabled}>
			<legend>{title}</legend>
			<Switch label={`Show the ${title.toLowerCase()}`} checked={banner.enabled} disabled={disabled} onCheckedChange={(enabled) => set({ enabled })} />
			<Select
				label={`${title} level`}
				options={LEVEL_OPTIONS}
				value={banner.level}
				disabled={disabled}
				onValueChange={(level) => set({ level: level as BannerLevel })}
			/>
			<Field
				label={`${title} text`}
				hint={`Markdown with links, bold, italic and code. ${bytes} of ${MAX_MARKDOWN_BYTES} bytes. ${entry.read_only_reason ?? ""}`}
				error={error}
			>
				{(control) => (
					<textarea
						{...control}
						className={classes.textarea}
						rows={3}
						spellCheck
						value={banner.markdown}
						disabled={disabled}
						onChange={(event) => set({ markdown: event.target.value })}
					/>
				)}
			</Field>
			{banner.markdown.trim() !== "" ? (
				<div className={classes.preview} data-level={banner.level}>
					<span className={classes.hint}>Preview</span>
					<SafeRichText source={banner.markdown} profile="banner" />
				</div>
			) : null}
		</fieldset>
	);
}
