import { Link } from "@tanstack/react-router";
import type { NavItem } from "@/app/nav";
import classes from "./Shell.module.css";

/** Primary destinations for narrow screens. */
export function BottomBar({ items }: { items: readonly NavItem[] }) {
	const bottom = items.filter((item) => item.bottom);
	if (bottom.length === 0) {
		return null;
	}
	return (
		<nav aria-label="Primary" className={classes.bottomBar}>
			<ul className={classes.bottomList}>
				{bottom.map((item) => (
					<li key={item.id} className={classes.bottomItem}>
						<Link to={item.to} activeOptions={{ exact: item.to === "/" }} className={classes.bottomLink}>
							<item.icon aria-hidden="true" className={classes.navIcon} />
							<span>{item.label}</span>
						</Link>
					</li>
				))}
			</ul>
		</nav>
	);
}
