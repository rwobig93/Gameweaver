import { MdSearch } from "react-icons/md";
import { TextField } from "@/components/ui";
import classes from "./ListToolbar.module.css";

export interface FilterOption {
	value: string;
	label: string;
}

export interface FilterGroup {
	/** URL key of the filter. */
	key: string;
	/** Accessible name of the chip group. */
	label: string;
	options: FilterOption[];
	value: string | undefined;
}

export interface ListToolbarProps {
	/** Accessible name of the search box. */
	searchLabel?: string;
	text: string;
	onTextChange: (text: string) => void;
	filters?: FilterGroup[];
	/** Called with the option value, or `undefined` when the active chip is pressed again. */
	onFilterChange?: (key: string, value: string | undefined) => void;
}

export function ListToolbar({ searchLabel = "Search", text, onTextChange, filters = [], onFilterChange }: ListToolbarProps) {
	return (
		<search className={classes.toolbar}>
			<div className={classes.search}>
				<TextField
					label={searchLabel}
					type="search"
					value={text}
					autoComplete="off"
					maxLength={200}
					onChange={(event) => onTextChange(event.target.value)}
					adornment={<MdSearch aria-hidden="true" />}
				/>
			</div>
			{filters.map((group) => (
				<fieldset key={group.key} className={classes.chips}>
					<legend className={classes.legend}>{group.label}</legend>
					<span className={classes.chipsLabel} aria-hidden="true">
						{group.label}
					</span>
					{group.options.map((option) => (
						<button
							key={option.value}
							type="button"
							className={classes.chip}
							aria-pressed={group.value === option.value}
							onClick={() => onFilterChange?.(group.key, group.value === option.value ? undefined : option.value)}
						>
							{option.label}
						</button>
					))}
				</fieldset>
			))}
		</search>
	);
}
