import { Link, useRouterState } from "@tanstack/react-router";
import { type ReactNode, useLayoutEffect } from "react";
import { create } from "zustand";
import { type Crumb, crumbsOf } from "./routeMeta";
import classes from "./Shell.module.css";

/** How many mounted pages show the trail in their own header. */
const useClaims = create(() => ({ count: 0 }));

function useTrail(): Crumb[] {
	const matches = useRouterState({ select: (state) => state.matches });
	const crumbs = crumbsOf(matches);
	// A single crumb only repeats the page title
	return crumbs.length > 1 ? crumbs : [];
}

function Trail({ crumbs, className }: { crumbs: readonly Crumb[]; className?: string | undefined }) {
	return (
		<nav aria-label="Breadcrumb" className={className}>
			<ol className={classes.crumbList}>
				{crumbs.map((crumb, index) => (
					<li key={crumb.id} className={classes.crumb}>
						{index === crumbs.length - 1 ? (
							<span aria-current="page">{crumb.label}</span>
						) : (
							<Link to={crumb.pathname} className={classes.crumbLink}>
								{crumb.label}
							</Link>
						)}
					</li>
				))}
			</ol>
		</nav>
	);
}

/**
 * The trail for `PageHeader breadcrumbs`, or undefined when there is nothing to show. Call it in the component that renders
 * the header; the shell then leaves its own copy out.
 */
export function useBreadcrumbs(): ReactNode {
	const crumbs = useTrail();
	const shown = crumbs.length > 0;
	useLayoutEffect(() => {
		if (!shown) {
			return;
		}
		useClaims.setState((state) => ({ count: state.count + 1 }));
		return () => useClaims.setState((state) => ({ count: state.count - 1 }));
	}, [shown]);
	return shown ? <Trail crumbs={crumbs} /> : undefined;
}

/** The shell's trail, for pages whose header does not carry it. */
export function Breadcrumbs() {
	const crumbs = useTrail();
	const claimed = useClaims((state) => state.count > 0);
	return claimed || crumbs.length === 0 ? null : <Trail crumbs={crumbs} className={classes.crumbsStrip} />;
}
