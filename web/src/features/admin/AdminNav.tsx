import { useRouteContext } from "@tanstack/react-router";
import { SectionNav } from "@/components/layout";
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

/** Links between the admin pages the signed-in account may open; nothing outside a signed-in route. */
export function AdminNav() {
	const { session } = useRouteContext({ strict: false }) as { session?: Session };
	return session ? (
		<div className={classes.nav}>
			<SectionNav label="Admin sections" items={visibleSections(session.permissions)} />
		</div>
	) : null;
}
