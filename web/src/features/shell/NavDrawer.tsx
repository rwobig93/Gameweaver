import type { NavItem } from "@/app/nav";
import { Drawer } from "./Drawer";
import { NavLinks } from "./NavLinks";
import classes from "./Shell.module.css";
import { useUiStore } from "./uiStore";

export interface NavDrawerProps {
	items: readonly NavItem[];
	/** Under 768px the navigation is an overlay drawer instead of the persistent rail. */
	overlay: boolean;
}

export function NavDrawer({ items, overlay }: NavDrawerProps) {
	const expanded = useUiStore((state) => state.navExpanded);
	const open = useUiStore((state) => state.mobileNavOpen);
	const setOpen = useUiStore((state) => state.setMobileNavOpen);

	if (overlay) {
		return (
			<Drawer open={open} onOpenChange={setOpen} side="left" title="Navigation">
				<nav aria-label="Main">
					<NavLinks items={items} onNavigate={() => setOpen(false)} />
				</nav>
			</Drawer>
		);
	}

	return (
		<nav aria-label="Main" className={`${classes.rail} ${expanded ? classes.railExpanded : ""}`}>
			<NavLinks items={items} collapsed={!expanded} />
		</nav>
	);
}
