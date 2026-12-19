import { type ReactNode, useEffect, useRef } from "react";
import classes from "./FloatingToolbar.module.css";

export interface FloatingToolbarProps {
	/** Accessible name of the toolbar. */
	label: string;
	/** Leading controls. */
	children: ReactNode;
	/** Trailing controls, for example an overflow menu. */
	end?: ReactNode;
}

const APP_BAR_PX = 48;
const GAP_PX = 8;
const BOTTOM_BAR_PX = 56;

/**
 * Page actions that follow the reader inside the main column. It uses `position: sticky`, so it keeps the width of the
 * column, and it reserves its height as scroll padding so a focused field is never scrolled under it.
 */
export function FloatingToolbar({ label, children, end }: FloatingToolbarProps) {
	const node = useRef<HTMLDivElement>(null);
	useEffect(() => {
		const element = node.current;
		const root = document.documentElement;
		if (!element) {
			return;
		}
		const apply = (): void => {
			root.style.scrollPaddingTop = `${APP_BAR_PX + GAP_PX + element.offsetHeight + GAP_PX}px`;
			root.style.scrollPaddingBottom = `${BOTTOM_BAR_PX + GAP_PX}px`;
		};
		apply();
		const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(apply);
		observer?.observe(element);
		return () => {
			observer?.disconnect();
			root.style.removeProperty("scroll-padding-top");
			root.style.removeProperty("scroll-padding-bottom");
		};
	}, []);

	return (
		<div ref={node} role="toolbar" aria-label={label} className={classes.toolbar}>
			<div className={classes.start}>{children}</div>
			{end ? <div className={classes.end}>{end}</div> : null}
		</div>
	);
}
