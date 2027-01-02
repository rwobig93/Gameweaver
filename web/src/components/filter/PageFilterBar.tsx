import { useSyncExternalStore } from "react";
import { ListToolbar } from "@/components/data";
import { Button } from "@/components/ui";
import type { PageFilter } from "./usePageFilter";
import type { SectionState } from "./useSectionState";

export interface PageFilterBarProps {
	filter: PageFilter;
	/** Adds "Expand all" and "Collapse all". */
	sections?: SectionState | undefined;
	label?: string;
}

/** The search box at the top of a settings page, with the number of matches. */
export function PageFilterBar({ filter, sections, label = "Filter this page" }: PageFilterBarProps) {
	const { registry } = filter;
	const count = useSyncExternalStore(registry.subscribe, () => registry.matches());
	const status = !filter.active ? "" : count === 0 ? "No matches" : `${count} ${count === 1 ? "match" : "matches"}`;
	return (
		<ListToolbar
			searchLabel={label}
			text={filter.text}
			onTextChange={filter.setText}
			end={
				<>
					<span role="status">{status}</span>
					{sections ? (
						<>
							<Button intent="neutral" variant="text" disabled={filter.active} onClick={() => sections.setAll(registry.collapsibleIds(), true)}>
								Expand all
							</Button>
							<Button intent="neutral" variant="text" disabled={filter.active} onClick={() => sections.setAll(registry.collapsibleIds(), false)}>
								Collapse all
							</Button>
						</>
					) : null}
				</>
			}
		/>
	);
}
