import { type ReactNode, useId, useState } from "react";
import { MdFilterList, MdSearch } from "react-icons/md";
import { Button, TextField } from "@/components/ui";
import { cx } from "@/components/ui/cx";
import { useMediaQuery } from "@/features/theme/mediaStore";
import { CARD_QUERY } from "./DataTable";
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
	text?: string;
	/** Leave out for a list without search. */
	onTextChange?: (text: string) => void;
	filters?: FilterGroup[];
	/** Called with the option value, or `undefined` when the active chip is pressed again. */
	onFilterChange?: (key: string, value: string | undefined) => void;
	/** Filter controls other than chips, for example a `Select`; they collapse with the chips. */
	children?: ReactNode;
	/** How many of the `children` filters are set, for the collapsed button. */
	activeChildren?: number;
	/** View controls at the end that stay visible, for example a `SegmentedControl`. */
	end?: ReactNode;
}

export function ListToolbar({
	searchLabel = "Search",
	text = "",
	onTextChange,
	filters = [],
	onFilterChange,
	children,
	activeChildren = 0,
	end,
}: ListToolbarProps) {
	const narrow = useMediaQuery(CARD_QUERY);
	const [open, setOpen] = useState(false);
	const panelId = useId();
	const collapsible = narrow && (filters.length > 0 || Boolean(children));
	const active = filters.filter((group) => group.value !== undefined).length + activeChildren;

	return (
		<search className={classes.toolbar}>
			{onTextChange ? (
				<div className={classes.search}>
					<TextField
						label={searchLabel}
						hideLabel
						placeholder={searchLabel}
						type="search"
						value={text}
						autoComplete="off"
						spellCheck={false}
						maxLength={200}
						onChange={(event) => onTextChange(event.target.value)}
						adornment={<MdSearch aria-hidden="true" />}
					/>
				</div>
			) : null}
			{collapsible ? (
				<Button
					intent="neutral"
					startIcon={<MdFilterList aria-hidden="true" />}
					aria-expanded={open}
					aria-controls={panelId}
					onClick={() => setOpen((current) => !current)}
				>
					Filters{active > 0 ? ` (${active})` : ""}
				</Button>
			) : null}
			<div id={panelId} className={cx(classes.filters, collapsible ? classes.collapsible : undefined)} hidden={collapsible && !open}>
				{filters.map((group) => (
					<fieldset key={group.key} className={classes.chips}>
						<legend className="gw-sr-only">{group.label}</legend>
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
				{children}
			</div>
			{end ? <div className={classes.end}>{end}</div> : null}
		</search>
	);
}
