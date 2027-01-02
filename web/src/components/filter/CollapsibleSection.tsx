import { useLocation } from "@tanstack/react-router";
import { use, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { Section, type SectionProps } from "@/components/layout";
import { Badge } from "@/components/ui";
import { PageFilterContext, type PageFilterValue, SectionContext } from "./context";
import type { FilterText } from "./matchesFilter";

export interface CollapsibleSectionProps extends Omit<SectionProps, "collapse" | "id"> {
	/** Unique on the page; a link to `#<id>` opens the section. */
	id: string;
	/** Always open and shown, for what must not be missed; afterwards it stays open until it is closed. */
	pinned?: boolean;
	/** Open and shown while a field inside is changed and not applied. */
	pinWhileChanged?: boolean;
	/** A failure that is not tied to one field; it opens and shows the section. */
	error?: boolean;
	/** Text the section is found by besides its title and fields. */
	terms?: FilterText;
	/** Also finds the section by the text it shows, for sections of facts rather than fields. */
	searchContent?: boolean;
}

/**
 * A `Section` that takes part in the page filter and, on pages with a section state, opens and closes.
 * Outside a `PageFilterScope` it is a plain `Section`.
 */
export function CollapsibleSection(props: CollapsibleSectionProps) {
	const page = use(PageFilterContext);
	if (!page) {
		const { pinned: _pinned, pinWhileChanged: _pin, error: _error, terms: _terms, searchContent: _search, ...section } = props;
		return <Section {...section} />;
	}
	return <ScopedSection {...props} page={page} />;
}

function plural(count: number, one: string, many: string): string {
	return `${count} ${count === 1 ? one : many}`;
}

function ScopedSection({
	page,
	id,
	title,
	actions,
	pinned = false,
	pinWhileChanged = false,
	error = false,
	terms,
	searchContent = false,
	children,
	...rest
}: CollapsibleSectionProps & { page: PageFilterValue }) {
	const { filter, sections } = page;
	const { registry } = filter;
	const ref = useRef<HTMLElement>(null);
	const badgesId = useId();
	const linked = useLocation({ select: (location) => location.hash === id });
	const matches = useSyncExternalStore(registry.subscribe, () => registry.sectionItems(id, "matched"));
	const changed = useSyncExternalStore(registry.subscribe, () => registry.sectionItems(id, "changed"));
	const errors = useSyncExternalStore(registry.subscribe, () => registry.sectionItems(id, "error"));
	const visible = useSyncExternalStore(registry.subscribe, () => registry.sectionItems(id, "shown"));
	const [textMatched, setTextMatched] = useState(false);

	useLayoutEffect(() => {
		const node = ref.current;
		const update = () => setTextMatched(filter.active && filter.matches([title, terms, searchContent ? node?.textContent : null]));
		update();
		if (!node || !searchContent || !filter.active) {
			return undefined;
		}
		// Shown text changes without the section rendering, for example when a query inside it answers
		const observer = new MutationObserver(update);
		observer.observe(node, { childList: true, subtree: true, characterData: true });
		return () => observer.disconnect();
	}, [filter, title, terms, searchContent]);

	const failed = error || errors > 0;
	const unsaved = changed > 0;
	const held = pinned || (pinWhileChanged && changed > 0);
	const shown = !filter.active || textMatched || matches > 0 || visible > 0 || failed || held;
	const collapsible = sections !== undefined;
	const open = !collapsible || held || filter.active || sections.isOpen(id);
	const set = sections?.set;

	useLayoutEffect(() => {
		registry.setSection(id, { open, collapsible, matched: textMatched && matches === 0 });
	}, [registry, id, open, collapsible, textMatched, matches]);
	useLayoutEffect(() => () => registry.removeSection(id), [registry, id]);

	useEffect(() => {
		if (unsaved || failed) {
			set?.(id, true);
		}
	}, [set, id, unsaved, failed]);

	// Also after "Collapse all", which does not close what is pinned and so must not decide how it is left
	const stored = sections?.isOpen(id);
	useEffect(() => {
		if (pinned && stored === false) {
			set?.(id, true);
		}
	}, [set, id, pinned, stored]);

	useEffect(() => {
		if (linked) {
			set?.(id, true);
			ref.current?.scrollIntoView({ block: "start" });
			ref.current?.querySelector<HTMLElement>("h2 > button, h3 > button, h4 > button")?.focus({ preventScroll: true });
		}
	}, [set, id, linked]);

	const value = useMemo(() => ({ id, title, open, shown, pinned: held }), [id, title, open, shown, held]);
	const badges = [
		filter.active && matches > 0 ? { tone: "info" as const, text: plural(matches, "match", "matches") } : null,
		errors > 0 ? { tone: "error" as const, text: plural(errors, "error", "errors") } : null,
		changed > 0 ? { tone: "warning" as const, text: `${changed} unsaved` } : null,
	].filter((badge) => badge !== null);

	return (
		<SectionContext value={value}>
			<Section
				{...rest}
				ref={ref}
				id={id}
				title={title}
				hidden={!shown}
				{...(collapsible
					? {
							collapse: {
								open,
								onToggle: held || filter.active ? undefined : () => sections.set(id, !open),
								describedBy: badges.length > 0 ? badgesId : undefined,
							},
						}
					: {})}
				actions={
					badges.length > 0 || actions ? (
						<>
							{badges.length > 0 ? (
								<span id={badgesId}>
									{badges.map((badge) => (
										<Badge key={badge.tone} tone={badge.tone}>
											{badge.text}
										</Badge>
									))}
								</span>
							) : null}
							{actions}
						</>
					) : null
				}
			>
				{children}
			</Section>
		</SectionContext>
	);
}
