import { Link, useRouter } from "@tanstack/react-router";
import { useState } from "react";
import { MdLogout } from "react-icons/md";
import { KeyValueList } from "@/components/data";
import { Section } from "@/components/layout";
import { Alert, Button, SegmentedControl, Select, Switch, Text } from "@/components/ui";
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
			<Section title="Account" level={3}>
				<div className={classes.account}>
					<p className={classes.name}>{user.display_name || user.username}</p>
					<Text tone="muted">{user.username}</Text>
					{user.email ? <Text tone="muted">{user.email}</Text> : null}
					<Text tone="muted">{permissions.admin ? "Admin" : permissions.roles.map((role) => role.name).join(", ") || "No roles"}</Text>
					<Link to="/account" onClick={() => setOpen(false)}>
						Account settings
					</Link>
				</div>
			</Section>

			<Section title="Theme" level={3}>
				<div className={classes.themes}>
					<SegmentedControl
						label="Theme"
						options={THEMES.map((theme) => ({ value: theme.id, label: theme.label }))}
						value={themeId}
						onChange={setTheme}
					/>
				</div>
				<span className="rainbow-label">
					<Switch label="Gamer Mode" checked={gamerMode} onCheckedChange={setGamerMode} />
				</span>
				<Select
					label="Motion"
					value={motion.preference}
					options={MOTION_PREFERENCES.map((value) => ({ value, label: MOTION_LABELS[value] }))}
					onValueChange={(value) => isMotionPreference(value) && motion.setPreference(value)}
				/>
			</Section>

			<Section title="Client" level={3}>
				<KeyValueList
					items={[
						{ label: "Timezone", value: dateTimeFormat.timeZone },
						{ label: "Session ends", value: formatExpiry(session.session.absolute_expiry) },
					]}
				/>
			</Section>

			{failed ? <Alert tone="error">Could not sign out. Try again.</Alert> : null}
			<Button intent="error" startIcon={<MdLogout aria-hidden="true" />} pending={signingOut} onClick={() => void signOut()}>
				Log out
			</Button>
		</Drawer>
	);
}
