import { Link } from "@tanstack/react-router";
import type { NavItem } from "@/app/nav";
import { Tooltip } from "@/components/ui";
import classes from "./Shell.module.css";

export interface NavLinksProps {
	items: readonly NavItem[];
	/** Icon-only rail: labels move into tooltips and the accessible name. */
	collapsed?: boolean;
	onNavigate?: () => void;
}

/** The navigation list used by the desktop rail and the overlay drawer. */
export function NavLinks({ items, collapsed = false, onNavigate }: NavLinksProps) {
	return (
		<ul className={classes.navList}>
			{items.map((item) => {
				const link = (
					<Link
						to={item.to}
						activeOptions={{ exact: item.to === "/" }}
						className={classes.navLink}
						aria-label={collapsed ? item.label : undefined}
						onClick={onNavigate}
					>
						<item.icon aria-hidden="true" className={classes.navIcon} />
						{collapsed ? null : <span className={classes.navLabel}>{item.label}</span>}
					</Link>
				);
				return (
					<li key={item.id}>
						{collapsed ? (
							<Tooltip content={item.label} side="right" delayDuration={200}>
								{link}
							</Tooltip>
						) : (
							link
						)}
					</li>
				);
			})}
		</ul>
	);
}
