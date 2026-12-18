import { useRouter } from "@tanstack/react-router";
import { MdMenu, MdRefresh } from "react-icons/md";
import { IconButton } from "@/components/ui";
import classes from "./Shell.module.css";
import type { Session } from "./session";
import { useUiStore } from "./uiStore";

export interface AppBarProps {
	session: Session;
	overlayNav: boolean;
}

function initialsOf(name: string): string {
	return name.trim().slice(0, 2).toUpperCase() || "?";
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
			<span className={classes.appName}>Gameweaver</span>
			<span className={classes.spacer} />
			<IconButton label="Refresh" intent="secondary" onClick={() => void router.invalidate()}>
				<MdRefresh />
			</IconButton>
			<button
				type="button"
				className={classes.avatar}
				aria-label={`Account and settings for ${session.user.display_name || session.user.username}`}
				onClick={() => setSettingsOpen(true)}
			>
				{initialsOf(session.user.display_name || session.user.username)}
			</button>
		</header>
	);
}
