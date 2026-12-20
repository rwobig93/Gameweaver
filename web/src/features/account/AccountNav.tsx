import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import classes from "./Account.module.css";

const LINKS = [
	{ to: "/account", label: "Profile" },
	{ to: "/account/security", label: "Security" },
	{ to: "/account/preferences", label: "Preferences" },
	{ to: "/account/notifications", label: "Notifications" },
	{ to: "/account/notification-channels", label: "My channels" },
	{ to: "/account/themes", label: "Themes" },
] as const;

/** Heading and links between the account pages. */
export function AccountPage({ title, children }: { title: string; children: ReactNode }) {
	return (
		<div className={classes.stack}>
			<h1>{title}</h1>
			<nav className={classes.nav} aria-label="Account">
				{LINKS.map((link) => (
					<Link key={link.to} to={link.to} className={classes.navLink} activeOptions={{ exact: true }}>
						{link.label}
					</Link>
				))}
			</nav>
			{children}
		</div>
	);
}
