import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Section, Stack } from "@/components/layout";
import { Alert, Button, EmptyState, ErrorState, SegmentedControl, Skeleton, TextField, useToast } from "@/components/ui";
import { type CustomColorMap, THEMES, useTheme } from "@/features/theme";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import classes from "./Account.module.css";
import { accountApi } from "./api";
import { ThemeImportExport } from "./ThemeImportExport";
import { ThemePreview } from "./ThemePreview";
import { type AccountTheme, COLOR_FIELDS, Contrast, ThemeFile } from "./themeFile";
import { UnsavedGuard } from "./UnsavedGuard";

const SLOT_IDS = ["custom-1", "custom-2", "custom-3"] as const;
type Slots = (AccountTheme | null)[];

function sameSlots(a: Slots, b: Slots): boolean {
	return JSON.stringify(a) === JSON.stringify(b);
}

function colorsOf(slots: Slots): CustomColorMap {
	const map: CustomColorMap = {};
	SLOT_IDS.forEach((id, index) => {
		const theme = ThemeFile.clean(slots[index]);
		if (theme) {
			map[id] = ThemeFile.toColors(theme);
		}
	});
	return map;
}

/** Picks the active theme (applied at once) and edits the three custom themes with an explicit save. */
export function ThemeEditor() {
	const queryClient = useQueryClient();
	const { toast } = useToast();
	const { themeId, setTheme, setCustomColors } = useTheme();
	const query = useQuery({ queryKey: queryKeys.account.preferences(), queryFn: () => accountApi.preferences(), retry: false });
	const [draft, setDraft] = useState<Slots | null>(null);
	const [slot, setSlot] = useState(0);

	const save = useMutation({
		mutationFn: (slots: Slots) => accountApi.patchPreferences({ custom_themes: slots }),
		onSuccess: (saved) => {
			queryClient.setQueryData(queryKeys.account.preferences(), saved);
			setCustomColors(colorsOf(saved.custom_themes));
			setDraft(null);
			toast({ tone: "success", title: "Themes saved" });
		},
	});

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	const saved: Slots = query.data.custom_themes;
	const slots = draft ?? saved;
	const dirty = !sameSlots(slots, saved);
	const current = slots[slot] ?? null;
	const allValid = slots.every((entry) => entry === null || ThemeFile.clean(entry) !== null);

	const change = (next: AccountTheme | null): void => {
		const copy = [...slots];
		copy[slot] = next;
		setDraft(copy);
	};

	return (
		<>
			<UnsavedGuard dirty={dirty} />
			<Section title="Active theme">
				<div>
					<SegmentedControl
						label="Theme"
						value={themeId}
						options={THEMES.map((theme) => ({
							value: theme.id,
							label: theme.id.startsWith("custom-") ? (slots[Number(theme.id.slice(-1)) - 1]?.name ?? theme.label) : theme.label,
						}))}
						onChange={setTheme}
					/>
				</div>
			</Section>

			<Section
				title="Custom themes"
				footer={
					<>
						<Button intent="neutral" disabled={!dirty} onClick={() => setDraft(null)}>
							Discard changes
						</Button>
						<Button variant="filled" disabled={!dirty || !allValid} pending={save.isPending} onClick={() => save.mutate(slots)}>
							Save themes
						</Button>
					</>
				}
			>
				<div>
					<SegmentedControl
						label="Slot"
						value={String(slot)}
						options={SLOT_IDS.map((_, index) => ({
							value: String(index),
							label: `Slot ${index + 1}${slots[index] ? `: ${slots[index]?.name}` : ""}`,
						}))}
						onChange={(value) => setSlot(Number(value))}
					/>
				</div>
				{current ? (
					<SlotForm theme={current} onChange={change} onClear={() => change(null)} />
				) : (
					<EmptyState
						level={3}
						title="Empty slot"
						description="Start from the default colours, or import a theme file below."
						action={<Button onClick={() => change(ThemeFile.blank(`Custom ${slot + 1}`))}>Create theme</Button>}
					/>
				)}
				<ThemeImportExport current={current && ThemeFile.clean(current) ? current : null} onImport={(theme) => change(theme)} />
				{save.isError ? <Alert tone="error">{describeError(save.error).message}</Alert> : null}
			</Section>
		</>
	);
}

function SlotForm({ theme, onChange, onClear }: { theme: AccountTheme; onChange: (theme: AccountTheme) => void; onClear: () => void }) {
	const valid = ThemeFile.clean(theme);
	const warnings = valid ? Contrast.warnings(valid) : [];
	return (
		<Stack>
			<div className={classes.fields}>
				<TextField label="Name" value={theme.name} maxLength={40} onChange={(event) => onChange({ ...theme, name: event.target.value })} />
			</div>
			<div className={classes.colors}>
				{COLOR_FIELDS.map(({ key, label }) => {
					const value = theme[key];
					const ok = ThemeFile.isHex(value);
					return (
						<div key={key} className={classes.color}>
							<input
								type="color"
								className={classes.picker}
								aria-label={`${label} colour picker`}
								value={ok ? value.toLowerCase() : "#000000"}
								onChange={(event) => onChange({ ...theme, [key]: event.target.value })}
							/>
							<TextField
								label={`${label} colour`}
								value={value}
								maxLength={7}
								spellCheck={false}
								error={ok ? undefined : "Use #RRGGBB"}
								onChange={(event) => onChange({ ...theme, [key]: event.target.value })}
							/>
						</div>
					);
				})}
			</div>
			{warnings.length > 0 ? (
				<Alert tone="warning" role="note">
					<ul aria-label="Contrast warnings">
						{warnings.map((warning) => (
							<li key={warning}>{warning}</li>
						))}
					</ul>
				</Alert>
			) : null}
			{valid ? <ThemePreview theme={valid} /> : <Alert tone="error">Fix the highlighted colours to see the preview.</Alert>}
			<div>
				<Button intent="error" onClick={onClear}>
					Clear slot
				</Button>
			</div>
		</Stack>
	);
}
