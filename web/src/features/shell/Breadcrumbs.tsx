import { Link, useRouterState } from "@tanstack/react-router";
import { crumbsOf } from "./routeMeta";
import classes from "./Shell.module.css";

export function Breadcrumbs() {
	const matches = useRouterState({ select: (state) => state.matches });
	const crumbs = crumbsOf(matches);
	if (crumbs.length === 0) {
		return null;
	}
	return (
		<nav aria-label="Breadcrumb" className={classes.crumbs}>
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
