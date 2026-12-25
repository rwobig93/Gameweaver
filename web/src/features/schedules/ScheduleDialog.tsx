import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { Button, Dialog, DialogClose, Select, Switch, Text, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { type Schedule, type ScheduleKind, schedulesApi, type TaskAction } from "./api";
import { ACTIONS, bodyOf, emptyForm, type FormState, formOf, PRESETS, problems } from "./form";
import classes from "./Schedules.module.css";

/** The next runs of the cadence in the form, computed by the server so zones and daylight saving agree. */
function Preview({ serverId, form }: { serverId: string; form: FormState }) {
	const ready = form.schedule.trim() !== "" && form.tz.trim() !== "";
	const query = useQuery({
		queryKey: queryKeys.schedules.preview(serverId, form.kind, form.schedule.trim(), form.tz.trim()),
		queryFn: () => schedulesApi.preview(serverId, form.kind, form.schedule.trim(), form.tz.trim()),
		enabled: ready,
		retry: false,
		staleTime: 60_000,
	});
	if (!ready) {
		return null;
	}
	if (query.isError) {
		return (
			<Text tone="muted" role="status">
				{describeError(query.error).message}
			</Text>
		);
	}
	if (!query.data) {
		return (
			<Text tone="muted" role="status">
				Working out the next runs
			</Text>
		);
	}
	return (
		<div>
			<Text tone="muted">Next runs, shown in your time zone:</Text>
			<ol className={classes.preview} aria-label="Next runs">
				{query.data.next_runs.map((at) => (
					<li key={at}>{formatDateTime(at)}</li>
				))}
			</ol>
		</div>
	);
}

function ActionFields({ form, set }: { form: FormState; set: (patch: Partial<FormState>) => void }) {
	const errors = problems(form);
	switch (form.action) {
		case "command":
			return (
				<TextField
					label="Console line"
					value={form.line}
					maxLength={1024}
					error={errors.line}
					onChange={(event) => set({ line: event.target.value })}
				/>
			);
		case "rcon":
			return (
				<TextField
					label="RCON command"
					value={form.command}
					maxLength={1024}
					error={errors.command}
					onChange={(event) => set({ command: event.target.value })}
				/>
			);
		case "update":
			return <Switch label="Verify the game files while updating" checked={form.validate} onCheckedChange={(validate) => set({ validate })} />;
		case "cleanup":
			return (
				<div className={classes.fields}>
					<TextField
						label="Log directory"
						hint="The key of a log directory of the game definition, for example logs."
						value={form.root}
						error={errors.root}
						onChange={(event) => set({ root: event.target.value })}
					/>
					<TextField
						label="File names to delete"
						hint="Patterns with * and ?, separated by commas."
						value={form.globs}
						error={errors.globs}
						spellCheck={false}
						onChange={(event) => set({ globs: event.target.value })}
					/>
					<TextField
						label="Older than (days)"
						inputMode="numeric"
						value={form.olderThanDays}
						error={errors.olderThanDays}
						onChange={(event) => set({ olderThanDays: event.target.value })}
					/>
				</div>
			);
		default:
			return null;
	}
}

interface ScheduleDialogProps {
	serverId: string;
	/** The schedule to edit; leave out to create one. */
	schedule?: Schedule;
	/** Zone of new schedules. */
	defaultTz: string;
	trigger: ReactNode;
}

/** Create or edit a scheduled task, with a cron helper and the next runs. */
export function ScheduleDialog({ serverId, schedule, defaultTz, trigger }: ScheduleDialogProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [open, setOpen] = useState(false);
	const [form, setForm] = useState<FormState>(() => (schedule ? formOf(schedule) : emptyForm(defaultTz)));
	const set = (patch: Partial<FormState>): void => setForm((current) => ({ ...current, ...patch }));
	const errors = problems(form);
	const valid = Object.keys(errors).length === 0;
	const save = useMutation({
		mutationFn: () => (schedule ? schedulesApi.replace(serverId, schedule.id, bodyOf(form)) : schedulesApi.create(serverId, bodyOf(form))),
		onSuccess: () => {
			toast({ title: schedule ? "Schedule saved" : "Schedule created", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.schedules.list(serverId) });
			setOpen(false);
		},
		onError: (error) => {
			const described = describeError(error);
			toast({ title: "Could not save the schedule", description: described.message, tone: "error" });
		},
	});
	const onOpenChange = (next: boolean): void => {
		if (next) {
			setForm(schedule ? formOf(schedule) : emptyForm(defaultTz));
		}
		setOpen(next);
	};
	return (
		<Dialog
			open={open}
			onOpenChange={onOpenChange}
			title={schedule ? "Edit scheduled task" : "New scheduled task"}
			description="Runs with your permissions: it is disabled if you lose the ones its action needs."
			trigger={trigger}
			footer={
				<>
					<DialogClose asChild>
						<Button intent="neutral">Cancel</Button>
					</DialogClose>
					<Button variant="filled" pending={save.isPending} disabled={!valid} onClick={() => save.mutate()}>
						Save
					</Button>
				</>
			}
		>
			<form
				className={classes.stack}
				aria-label="Scheduled task"
				onSubmit={(event) => {
					event.preventDefault();
					if (valid) {
						save.mutate();
					}
				}}
			>
				<TextField label="Name" value={form.name} maxLength={64} error={errors.name} onChange={(event) => set({ name: event.target.value })} />
				<Select
					showLabel
					label="Action"
					value={form.action}
					options={ACTIONS.map((a) => ({ value: a.value, label: a.label }))}
					onValueChange={(value) => set({ action: value as TaskAction })}
				/>
				<Text tone="muted">{ACTIONS.find((a) => a.value === form.action)?.hint}</Text>
				<ActionFields form={form} set={set} />
				<Select
					showLabel
					label="Ready-made schedules"
					placeholder="Pick a ready-made schedule"
					options={PRESETS.map((p) => ({ value: p.value, label: p.label }))}
					onValueChange={(value) => {
						const preset = PRESETS.find((p) => p.value === value);
						if (preset) {
							set({ kind: preset.kind, schedule: preset.schedule });
						}
					}}
				/>
				<div className={classes.fields}>
					<Select
						showLabel
						label="Schedule type"
						value={form.kind}
						options={[
							{ value: "daily_at", label: "Every day at a time" },
							{ value: "cron", label: "Cron expression" },
						]}
						onValueChange={(value) => set({ kind: value as ScheduleKind })}
					/>
					<TextField
						label={form.kind === "cron" ? "Cron (five fields)" : "Time (HH:MM, 24 hours)"}
						hint={form.kind === "cron" ? "Minute, hour, day of month, month, day of week. 0 4 * * 1 is Mondays at 04:00." : undefined}
						value={form.schedule}
						error={errors.schedule}
						spellCheck={false}
						onChange={(event) => set({ schedule: event.target.value })}
					/>
					<TextField
						label="Time zone"
						hint="An IANA name such as Europe/Berlin."
						value={form.tz}
						spellCheck={false}
						onChange={(event) => set({ tz: event.target.value })}
					/>
				</div>
				<Preview serverId={serverId} form={form} />
				<div className={classes.fields}>
					<TextField
						label="Warn players (minutes ahead)"
						hint="0 sends no warning."
						inputMode="numeric"
						value={form.warnBeforeMinutes}
						error={errors.warnBeforeMinutes}
						onChange={(event) => set({ warnBeforeMinutes: event.target.value })}
					/>
					<Select
						showLabel
						label="Warn through"
						value={form.warnVia}
						options={[
							{ value: "console", label: "Console" },
							{ value: "rcon", label: "RCON" },
						]}
						onValueChange={(value) => set({ warnVia: value as "console" | "rcon" })}
					/>
				</div>
				{Number(form.warnBeforeMinutes) > 0 ? (
					<TextField
						label="Warning text"
						hint="{minutes}, {seconds} and {action} are filled in."
						value={form.warnTemplate}
						maxLength={256}
						error={errors.warnTemplate}
						onChange={(event) => set({ warnTemplate: event.target.value })}
					/>
				) : null}
				<Select
					showLabel
					label="If the run was missed"
					value={form.missedPolicy}
					options={[
						{ value: "skip", label: "Skip it and wait for the next time" },
						{ value: "run_once", label: "Run once when the server is back" },
					]}
					onValueChange={(value) => set({ missedPolicy: value as "skip" | "run_once" })}
				/>
				<Switch label="Enabled" checked={form.enabled} onCheckedChange={(enabled) => set({ enabled })} />
			</form>
		</Dialog>
	);
}
