import { createContext } from "react";
import type { PageFilter } from "./usePageFilter";
import type { SectionState } from "./useSectionState";

export interface PageFilterValue {
	filter: PageFilter;
	/** Set on pages whose sections open and close. */
	sections: SectionState | undefined;
}

export interface SectionValue {
	id: string;
	/** Part of the text of every field inside. */
	title: string;
	open: boolean;
	/** False while the filter hides the section. */
	shown: boolean;
	/** The section stays open and shown, so its changed fields stay shown too. */
	pinned: boolean;
}

export const PageFilterContext = createContext<PageFilterValue | null>(null);
export const SectionContext = createContext<SectionValue | null>(null);
