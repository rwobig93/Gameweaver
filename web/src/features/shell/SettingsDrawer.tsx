import { Link, useRouter } from "@tanstack/react-router";
import { useState } from "react";
import { MdLogout } from "react-icons/md";
import { Button, Select, Switch } from "@/components/ui";
import { isMotionPreference, MOTION_PREFERENCES, THEMES, useTheme } from "@/features/theme";
import { dateTimeFormat, formatDateTime } from "@/lib/format/dateTime";
import { Drawer } from "./Drawer";
import classes from "./SettingsDrawer.module.css";
import { type Session, sessionClient } from "./session";
import { useUiStore } from "./uiStore";

const MOTION_LABELS = { system: "Follow system", reduced: "Reduced", full: "Full" } as const;

function formatExpiry(iso: string): string {
	return formatDateTime(iso);
}

export function SettingsDrawer({ session }: { session: Session }) {
	const router = useRouter();
	const open = useUiStore((state) => state.settingsOpen);
	const setOpen = useUiStore((state) => state.setSettingsOpen);
	const { themeId, setTheme, gamerMode, setGamerMode, motion } = useTheme();
	const [signingOut, setSigningOut] = useState(false);
	const [failed, setFailed] = useState(false);
	const { user, permissions } = session;

	const signOut = async (): Promise<void> => {
		setSigningOut(true);
		setFailed(false);
		try {
			await sessionClient.logout();
			setOpen(false);
			await router.navigate({ to: "/login" });
		} catch {
			setFailed(true);
		} finally {
			setSigningOut(false);
		}
	};

	return (
		<Drawer open={open} onOpenChange={setOpen} side="right" title="Settings">
			<section className={classes.card} aria-label="Account">
				<p className={classes.name}>{user.display_name || user.username}</p>
				<p className={classes.muted}>{user.username}</p>
				{user.email ? <p className={classes.muted}>{user.email}</p> : null}
				<p className={classes.muted}>{permissions.admin ? "Admin" : permissions.roles.map((role) => role.name).join(", ") || "No roles"}</p>
				<Link to="/account" onClick={() => setOpen(false)}>
					Account settings
				</Link>
			</section>

			<section className={classes.group} aria-labelledby="settings-theme">
				<h3 id="settings-theme" className={classes.heading}>
					Theme
				</h3>
				<div className={classes.themes}>
					{THEMES.map((theme) => (
						<Button
							key={theme.id}
							intent="secondary"
							variant={theme.id === themeId ? "filled" : "outlined"}
							aria-pressed={theme.id === themeId}
							onClick={() => setTheme(theme.id)}
						>
							{theme.label}
						</Button>
					))}
				</div>
				<Switch label="Gamer Mode" checked={gamerMode} onCheckedChange={setGamerMode} />
				<Select
					label="Motion"
					value={motion.preference}
					options={MOTION_PREFERENCES.map((value) => ({ value, label: `Motion: ${MOTION_LABELS[value]}` }))}
					onValueChange={(value) => isMotionPreference(value) && motion.setPreference(value)}
				/>
			</section>

			<section className={classes.group} aria-labelledby="settings-client">
				<h3 id="settings-client" className={classes.heading}>
					Client
				</h3>
				<dl className={classes.info}>
					<dt>Timezone</dt>
					<dd>{dateTimeFormat.timeZone}</dd>
					<dt>Session ends</dt>
					<dd>{formatExpiry(session.session.absolute_expiry)}</dd>
				</dl>
			</section>

			{failed ? (
				<p role="alert" className={classes.error}>
					Could not sign out. Try again.
				</p>
			) : null}
			<Button intent="error" startIcon={<MdLogout aria-hidden="true" />} pending={signingOut} onClick={() => void signOut()}>
				Log out
			</Button>
		</Drawer>
	);
}
