import { Outlet } from "@tanstack/react-router";
import { visibleNavItems } from "@/app/nav";
import { useMediaQuery } from "@/features/theme/mediaStore";
import { AppBar } from "./AppBar";
import { BottomBar } from "./BottomBar";
import { Breadcrumbs } from "./Breadcrumbs";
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

	return (
		<div className={classes.shell}>
			<AppBar session={session} overlayNav={narrow} />
			<div className={classes.body}>
				<NavDrawer items={items} overlay={narrow} />
				<div className={classes.content}>
					<Breadcrumbs />
					<Main>
						<Outlet />
					</Main>
				</div>
			</div>
			{narrow ? <BottomBar items={items} /> : null}
			<SettingsDrawer session={session} />
		</div>
	);
}
