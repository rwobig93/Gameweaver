import { Link } from "@tanstack/react-router";
import type { Session } from "@/features/shell/session";
import classes from "./Admin.module.css";
import { mayUse } from "./guard";

export interface AdminSection {
	to: string;
	label: string;
	/** Global verb needed; `null` is Admin only. */
	verb: string | null;
}

/** Admin pages in menu order; each shows only to accounts that may open it. */
export const ADMIN_SECTIONS: readonly AdminSection[] = [
	{ to: "/admin/settings", label: "Settings", verb: "settings.manage" },
	{ to: "/admin/email", label: "Email", verb: "settings.manage" },
	{ to: "/admin/notification-channels", label: "Notification channels", verb: "settings.manage" },
	{ to: "/admin/auth-providers", label: "Sign-in providers", verb: "settings.manage" },
	{ to: "/admin/users", label: "Users", verb: "user.manage" },
	{ to: "/admin/roles", label: "Roles", verb: "role.manage" },
	{ to: "/admin/security", label: "Security", verb: null },
	{ to: "/admin/ip-rules", label: "IP rules", verb: "settings.manage" },
	{ to: "/admin/audit", label: "Audit", verb: "audit.read" },
	{ to: "/admin/troubleshoot", label: "Troubleshooting", verb: "audit.read" },
	{ to: "/admin/jobs", label: "Jobs", verb: "jobs.manage" },
	{ to: "/admin/updates", label: "Updates", verb: "system.update" },
];

export function visibleSections(permissions: Session["permissions"]): AdminSection[] {
	return ADMIN_SECTIONS.filter((section) => mayUse(permissions, section.verb));
}

/** Links between the admin pages the signed-in account may open. */
export function AdminNav({ permissions }: { permissions: Session["permissions"] }) {
	return (
		<nav aria-label="Admin sections" className={classes.nav}>
			<ul className={classes.navList}>
				{visibleSections(permissions).map((section) => (
					<li key={section.to}>
						<Link to={section.to} className={classes.navLink} activeProps={{ "aria-current": "page" }}>
							{section.label}
						</Link>
					</li>
				))}
			</ul>
		</nav>
	);
}
