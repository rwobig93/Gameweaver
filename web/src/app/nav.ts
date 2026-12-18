import type { IconType } from "react-icons";
import { MdAdminPanelSettings, MdDashboard } from "react-icons/md";
import type { Session } from "@/features/shell/session";

export interface NavItem {
	id: string;
	label: string;
	icon: IconType;
	to: string;
	/** Global verb needed to see the entry; `null` shows it to everyone signed in. Admins see every entry. */
	verb: string | null;
	/** Shown in the bottom bar on narrow screens. */
	bottom?: boolean;
}

/** Append-only: each feature adds its own entry here. */
export const NAV_ITEMS: readonly NavItem[] = [
	{ id: "dashboard", label: "Dashboard", icon: MdDashboard, to: "/", verb: null, bottom: true },
	{ id: "admin", label: "Admin", icon: MdAdminPanelSettings, to: "/admin", verb: "settings.manage" },
];

export function visibleNavItems(permissions: Session["permissions"], items: readonly NavItem[] = NAV_ITEMS): NavItem[] {
	return items.filter((item) => item.verb === null || permissions.admin || permissions.verbs.includes(item.verb));
}
