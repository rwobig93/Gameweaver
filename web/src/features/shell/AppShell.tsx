import { Outlet } from "@tanstack/react-router";
import { useEffect } from "react";
import { visibleNavItems } from "@/app/nav";
import { BottomBanner, TopBanners } from "@/features/admin/settings";
import { useMediaQuery } from "@/features/theme/mediaStore";
import { wsManager } from "@/lib/ws/manager";
import { AppBar } from "./AppBar";
import { BottomBar } from "./BottomBar";
import { Breadcrumbs } from "./Breadcrumbs";
import { ConnectionBanner } from "./ConnectionBanner";
import { Main } from "./Main";
import { NavDrawer } from "./NavDrawer";
import { SettingsDrawer } from "./SettingsDrawer";
import classes from "./Shell.module.css";
import type { Session } from "./session";

export const NARROW_QUERY = "(max-width: 767.98px)";

/** App bar, navigation, breadcrumbs and the page outlet for signed-in routes. */
export function AppShell({ session }: { session: Session }) {
	const narrow = useMediaQuery(NARROW_QUERY);
	const items = visibleNavItems(session.permissions);

	useEffect(() => wsManager.start(), []);

	return (
		<div className={classes.shell}>
			<AppBar session={session} overlayNav={narrow} />
			<div className={classes.body}>
				<NavDrawer items={items} overlay={narrow} />
				<div className={classes.content}>
					<div className={classes.column}>
						<ConnectionBanner />
						<TopBanners session={session} />
						<Breadcrumbs />
						<Main>
							<Outlet />
						</Main>
						<BottomBanner session={session} />
					</div>
				</div>
			</div>
			{narrow ? <BottomBar items={items} /> : null}
			<SettingsDrawer session={session} />
		</div>
	);
}
