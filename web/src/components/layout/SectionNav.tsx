import { Link, useRouterState } from "@tanstack/react-router";
import { useEffect, useRef } from "react";
import { cx } from "@/components/ui/cx";
import tabs from "@/components/ui/Tabs.module.css";
import classes from "./SectionNav.module.css";

export interface SectionNavItem {
	to: string;
	label: string;
	/** Active only on this exact path; defaults to true when another item lives under it. */
	exact?: boolean;
}

export interface SectionNavProps {
	/** Accessible name of the navigation. */
	label: string;
	items: readonly SectionNavItem[];
	/** Wraps the links onto more lines from 768px instead of scrolling sideways. */
	wrap?: boolean;
}

/** Links between the pages of one area, styled like tabs; scrolls sideways when the links do not fit. */
export function SectionNav({ label, items, wrap = false }: SectionNavProps) {
	const list = useRef<HTMLUListElement>(null);
	const path = useRouterState({ select: (state) => state.location.pathname });

	// Brings the current link into view without scrolling the page
	useEffect(() => {
		const element = list.current;
		const current = path ? element?.querySelector<HTMLElement>('[aria-current="page"]') : null;
		if (element && current) {
			const box = element.getBoundingClientRect();
			const link = current.getBoundingClientRect();
			if (link.left < box.left || link.right > box.right) {
				element.scrollLeft += link.left - box.left - (box.width - link.width) / 2;
			}
		}
	}, [path]);

	return (
		<nav aria-label={label} className={classes.nav}>
			<ul ref={list} className={cx(tabs.list, classes.list, wrap && classes.wrap)}>
				{items.map((item) => (
					<li key={item.to} className={classes.item}>
						<Link
							to={item.to}
							className={cx(tabs.trigger, classes.link)}
							activeOptions={{ exact: item.exact ?? items.some((other) => other.to.startsWith(`${item.to}/`)) }}
						>
							{item.label}
						</Link>
					</li>
				))}
			</ul>
		</nav>
	);
}
