import { type ReactNode, use, useEffect, useId, useLayoutEffect, useRef } from "react";
import { PageFilterContext, SectionContext } from "./context";
import type { FilterText } from "./matchesFilter";

export interface FilterItemProps {
	/** Everything the field can be found by. Never pass the value of a secret. */
	terms: FilterText;
	/** The field holds a change that is not saved. */
	changed?: boolean;
	/** The field was refused: it shows whatever the filter says, opens its section and takes the focus. */
	error?: boolean;
	/** `li` inside a list. */
	as?: "div" | "li";
	className?: string | undefined;
	children: ReactNode;
}

/** One field, or one block that is found as a whole. It is hidden rather than unmounted, so it keeps its state. */
export function FilterItem({ terms, changed = false, error = false, as, className, children }: FilterItemProps) {
	const page = use(PageFilterContext);
	const section = use(SectionContext);
	const id = useId();
	const ref = useRef<HTMLDivElement & HTMLLIElement>(null);
	const registry = page?.filter.registry;
	const matched = page?.filter.active === true && page.filter.matches([terms, section?.title]);
	const shown = !page?.filter.active || matched || error || (changed && section?.pinned === true);
	const sectionId = section?.id ?? "";
	// A hidden field cannot take the focus
	const reachable = section === null || (section.open && section.shown);

	useLayoutEffect(() => {
		registry?.setItem(id, { section: sectionId, shown, matched, changed, error });
	}, [registry, id, sectionId, shown, matched, changed, error]);
	useLayoutEffect(() => () => registry?.removeItem(id), [registry, id]);

	// The first refused field of the page takes the focus, once its section is open and shown
	useEffect(() => {
		const node = ref.current;
		if (error && reachable && node && document.querySelector("[data-filter-error]") === node) {
			const control = node.querySelector<HTMLElement>("[aria-invalid='true']") ?? node.querySelector<HTMLElement>("input, textarea, select, button");
			control?.focus();
		}
	}, [error, reachable]);

	const Tag = as ?? "div";
	if (!page) {
		return as || className ? <Tag className={className}>{children}</Tag> : children;
	}
	return (
		<Tag ref={ref} className={className} hidden={!shown} data-filter-error={error || undefined}>
			{children}
		</Tag>
	);
}
