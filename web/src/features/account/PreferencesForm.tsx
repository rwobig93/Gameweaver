import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useMemo, useState } from "react";
import { Section } from "@/components/layout";
import { Alert, Button, ErrorState, Select, Skeleton, Switch } from "@/components/ui";
import { useUiStore } from "@/features/shell/uiStore";
import { isMotionPreference, MOTION_PREFERENCES, THEMES, useTheme } from "@/features/theme";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import classes from "./Account.module.css";
import { accountApi, type Preferences } from "./api";
import { UnsavedGuard } from "./UnsavedGuard";

const MOTION_LABELS = { system: "Follow system", reduced: "Reduced", full: "Full" } as const;
const BROWSER_ZONE = "browser";

interface Display {
	density: string;
	timezone: string;
	drawerOpen: boolean;
}

function displayOf(preferences: Preferences): Display {
	return { density: preferences.density, timezone: preferences.timezone ?? BROWSER_ZONE, drawerOpen: preferences.drawer_open };
}

function timeZones(): string[] {
	try {
		return Intl.supportedValuesOf("timeZone");
	} catch {
		return ["UTC"];
	}
}

/** Appearance applies at once and is saved in the background; display options are saved with the button. */
export function PreferencesForm() {
	const queryClient = useQueryClient();
	const { themeId, setTheme, gamerMode, setGamerMode, motion } = useTheme();
	const query = useQuery({ queryKey: queryKeys.account.preferences(), queryFn: () => accountApi.preferences(), retry: false });
	const [draft, setDraft] = useState<Display | null>(null);
	const zones = useMemo(() => timeZones(), []);

	const save = useMutation({
		mutationFn: (display: Display) =>
			accountApi.patchPreferences({
				density: display.density,
				timezone: display.timezone === BROWSER_ZONE ? null : display.timezone,
				drawer_open: display.drawerOpen,
			}),
		onSuccess: (saved) => {
			queryClient.setQueryData(queryKeys.account.preferences(), saved);
			useUiStore.setState({ navExpanded: saved.drawer_open });
			setDraft(null);
		},
	});

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	const stored = displayOf(query.data);
	const display = draft ?? stored;
	const dirty = JSON.stringify(display) !== JSON.stringify(stored);
	const edit = (change: Partial<Display>): void => setDraft({ ...display, ...change });

	return (
		<>
			<UnsavedGuard dirty={dirty} />
			<Section title="Appearance">
				<div className={classes.fields}>
					<Select
						label="Theme"
						showLabel
						value={themeId}
						options={THEMES.map((theme) => ({ value: theme.id, label: theme.label }))}
						onValueChange={(value) => setTheme(THEMES.find((theme) => theme.id === value)?.id ?? null)}
					/>
					<Select
						label="Motion"
						showLabel
						value={motion.preference}
						options={MOTION_PREFERENCES.map((value) => ({ value, label: MOTION_LABELS[value] }))}
						onValueChange={(value) => isMotionPreference(value) && motion.setPreference(value)}
					/>
					<span className="rainbow-label">
						<Switch label="Gamer Mode" checked={gamerMode} onCheckedChange={setGamerMode} />
					</span>
				</div>
			</Section>
			<Section
				title="Display"
				footer={
					<>
						<Button intent="neutral" disabled={!dirty} onClick={() => setDraft(null)}>
							Discard changes
						</Button>
						<Button variant="filled" disabled={!dirty} pending={save.isPending} onClick={() => save.mutate(display)}>
							Save
						</Button>
					</>
				}
			>
				<div className={classes.fields}>
					<Select
						label="Density"
						showLabel
						value={display.density}
						options={[
							{ value: "comfortable", label: "Comfortable" },
							{ value: "compact", label: "Compact" },
						]}
						onValueChange={(value) => edit({ density: value })}
					/>
					<Select
						label="Time zone"
						showLabel
						value={display.timezone}
						options={[{ value: BROWSER_ZONE, label: "Browser default" }, ...zones.map((zone) => ({ value: zone, label: zone }))]}
						onValueChange={(value) => edit({ timezone: value })}
					/>
					<Switch label="Navigation expanded" checked={display.drawerOpen} onCheckedChange={(checked) => edit({ drawerOpen: checked })} />
				</div>
				{save.isError ? <Alert tone="error">{describeError(save.error).message}</Alert> : null}
			</Section>
		</>
	);
}
