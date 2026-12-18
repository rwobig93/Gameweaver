import { useRouterState } from "@tanstack/react-router";
import { useEffect, useRef } from "react";
import { crumbsOf, pageTitle } from "./routeMeta";

export const MAIN_ID = "main-content";

/** Keeps `document.title` current and moves focus to the page heading (or `<main>`) after each navigation. */
export function useRouteFocus(): void {
	const { pathname, title } = useRouterState({
		select: (state) => ({ pathname: state.resolvedLocation?.pathname ?? null, title: pageTitle(crumbsOf(state.matches)) }),
	});
	const lastPathname = useRef<string | null>(null);

	useEffect(() => {
		document.title = title;
	}, [title]);

	useEffect(() => {
		if (pathname === null || pathname === lastPathname.current) {
			return;
		}
		const initial = lastPathname.current === null;
		lastPathname.current = pathname;
		if (initial) {
			return;
		}
		const main = document.getElementById(MAIN_ID);
		const target = main?.querySelector<HTMLElement>("h1") ?? main;
		if (target) {
			target.tabIndex = -1;
			target.focus();
		}
	}, [pathname]);
}
