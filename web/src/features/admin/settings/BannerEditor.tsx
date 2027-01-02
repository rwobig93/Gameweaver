import { FilterItem } from "@/components/filter";
import { SafeRichText } from "@/components/safe";
import { Alert, Select, Switch, Text, TextArea } from "@/components/ui";
import classes from "../Admin.module.css";
import type { SettingEntry } from "./api";
import { type BannerLevel, type BannerValue, LEVELS, MAX_MARKDOWN_BYTES, readBanner } from "./bannerValue";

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

/** Edits one banner: shown or not, how prominent, and its markdown with a sanitized preview. */
export function BannerEditor({ entry, title, draft, error, onChange }: BannerEditorProps) {
	const banner = readBanner(draft !== undefined ? draft : entry.value);
	const disabled = entry.read_only;
	const bytes = byteLength(banner.markdown);
	const set = (patch: Partial<BannerValue>): void => onChange(entry.key, { ...banner, ...patch });

	const terms = [title, entry.key, entry.description, banner.enabled ? "on" : "off", banner.level, banner.markdown, entry.read_only_reason];

	return (
		<FilterItem terms={terms} changed={draft !== undefined} error={error !== undefined}>
			<fieldset className={`${classes.block} ${classes.stretch}`} disabled={disabled}>
				<legend className="gw-sr-only">{title}</legend>
				<div className={classes.between}>
					<Switch
						label={`Show the ${title.toLowerCase()}`}
						checked={banner.enabled}
						disabled={disabled}
						onCheckedChange={(enabled) => set({ enabled })}
					/>
					<Text as="span" tone="muted" size="sm" mono>
						{entry.key}
					</Text>
				</div>
				<Select
					label={`${title} level`}
					showLabel
					options={LEVEL_OPTIONS}
					value={banner.level}
					disabled={disabled}
					onValueChange={(level) => set({ level: level as BannerLevel })}
				/>
				<TextArea
					label={`${title} text`}
					hint={`Markdown with links, bold, italic and code. ${bytes} of ${MAX_MARKDOWN_BYTES} bytes. ${entry.read_only_reason ?? ""}`}
					error={error}
					mono
					rows={3}
					spellCheck
					value={banner.markdown}
					disabled={disabled}
					onChange={(event) => set({ markdown: event.target.value })}
				/>
				{banner.markdown.trim() !== "" ? (
					<>
						<Text tone="muted" size="sm">
							Preview
						</Text>
						<Alert tone={banner.level} role="note">
							<SafeRichText source={banner.markdown} profile="banner" />
						</Alert>
					</>
				) : null}
			</fieldset>
		</FilterItem>
	);
}
