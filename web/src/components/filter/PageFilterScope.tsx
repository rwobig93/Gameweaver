import { type ReactNode, useMemo } from "react";
import { PageFilterContext } from "./context";
import type { PageFilter } from "./usePageFilter";
import type { SectionState } from "./useSectionState";

export interface PageFilterScopeProps {
	filter: PageFilter;
	/** Makes the sections inside open and close. */
	sections?: SectionState | undefined;
	children: ReactNode;
}

/** Ties the `CollapsibleSection`s and `FilterItem`s inside to the page's filter and open state. */
export function PageFilterScope({ filter, sections, children }: PageFilterScopeProps) {
	const value = useMemo(() => ({ filter, sections }), [filter, sections]);
	return <PageFilterContext value={value}>{children}</PageFilterContext>;
}
