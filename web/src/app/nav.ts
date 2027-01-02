import type { IconType } from "react-icons";
import { MdAdminPanelSettings, MdBolt, MdDashboard, MdDns, MdHistory, MdPeople, MdSchedule, MdSportsEsports, MdStorage, MdTune } from "react-icons/md";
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
	{ id: "games", label: "Games", icon: MdSportsEsports, to: "/games", verb: "game.view" },
	{ id: "profiles", label: "Profiles", icon: MdTune, to: "/profiles", verb: "profile.view" },
	{ id: "hosts", label: "Hosts", icon: MdDns, to: "/hosts", verb: "host.view" },
	{ id: "servers", label: "Servers", icon: MdStorage, to: "/servers", verb: null, bottom: true },
	{ id: "users", label: "Users", icon: MdPeople, to: "/admin/users", verb: "user.manage" },
	{ id: "audit", label: "Audit", icon: MdHistory, to: "/admin/audit", verb: "audit.read" },
	{ id: "jobs", label: "Jobs", icon: MdSchedule, to: "/admin/jobs", verb: "jobs.manage" },
	{ id: "activity", label: "Activity", icon: MdBolt, to: "/activity", verb: null },
];

export function visibleNavItems(permissions: Session["permissions"], items: readonly NavItem[] = NAV_ITEMS): NavItem[] {
	return items.filter((item) => item.verb === null || permissions.admin || permissions.verbs.includes(item.verb));
}
