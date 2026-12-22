import { useRouter } from "@tanstack/react-router";
import { MdMenu, MdRefresh } from "react-icons/md";
import { BrandMark } from "@/components/brand";
import { IconButton } from "@/components/ui";
import { UserAvatar } from "@/features/account/UserAvatar";
import { BalanceBadge } from "@/features/currency";
import { JobToasts, NotificationBell } from "@/features/notifications";
import classes from "./Shell.module.css";
import type { Session } from "./session";
import { useUiStore } from "./uiStore";

export interface AppBarProps {
	session: Session;
	overlayNav: boolean;
}

export function AppBar({ session, overlayNav }: AppBarProps) {
	const router = useRouter();
	const expanded = useUiStore((state) => state.navExpanded);
	const mobileOpen = useUiStore((state) => state.mobileNavOpen);
	const toggleExpanded = useUiStore((state) => state.toggleNavExpanded);
	const setMobileOpen = useUiStore((state) => state.setMobileNavOpen);
	const setSettingsOpen = useUiStore((state) => state.setSettingsOpen);

	return (
		<header className={classes.appBar}>
			<IconButton
				label={overlayNav ? "Open navigation" : expanded ? "Collapse navigation" : "Expand navigation"}
				intent="secondary"
				aria-expanded={overlayNav ? mobileOpen : expanded}
				onClick={() => (overlayNav ? setMobileOpen(true) : toggleExpanded())}
			>
				<MdMenu />
			</IconButton>
			<BrandMark size={28} decorative />
			<span className={classes.appName}>Gameweaver</span>
			<span className={classes.spacer} />
			{session.permissions.admin || session.permissions.verbs.includes("jobs.manage") ? <JobToasts /> : null}
			<NotificationBell userId={session.user.id} />
			<BalanceBadge />
			<IconButton label="Refresh" intent="secondary" onClick={() => void router.invalidate()}>
				<MdRefresh />
			</IconButton>
			<button type="button" className={classes.avatar} onClick={() => setSettingsOpen(true)}>
				<UserAvatar userId={session.user.id} name={session.user.display_name || session.user.username} />
				<span className="gw-sr-only">Account and settings for {session.user.display_name || session.user.username}</span>
			</button>
		</header>
	);
}
