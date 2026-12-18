import type { AnyRouteMatch } from "@tanstack/react-router";

export const APP_NAME = "Gameweaver";

export type CrumbSource = string | ((match: AnyRouteMatch) => string);

declare module "@tanstack/react-router" {
	interface StaticDataRouteOption {
		/** Breadcrumb and page title of the route; a function resolves it from loader data or params. */
		crumb?: CrumbSource;
	}
}

export interface Crumb {
	id: string;
	label: string;
	pathname: string;
}

/** The breadcrumb trail of the matched routes, in order. */
export function crumbsOf(matches: readonly AnyRouteMatch[]): Crumb[] {
	const crumbs: Crumb[] = [];
	for (const match of matches) {
		const source = match.staticData?.crumb;
		if (source === undefined) {
			continue;
		}
		crumbs.push({ id: match.id, label: typeof source === "function" ? source(match) : source, pathname: match.pathname });
	}
	return crumbs;
}

export function pageTitle(crumbs: readonly Crumb[]): string {
	const page = crumbs.at(-1)?.label;
	return page ? `${page} - ${APP_NAME}` : APP_NAME;
}
