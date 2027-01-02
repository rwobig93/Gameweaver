import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { MdAdd } from "react-icons/md";
import { SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Badge, Button, ConfirmDestructive, EmptyState, ErrorState, Skeleton, Switch, Text, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { type Schedule, schedulesApi } from "./api";
import { ACTIONS, bodyOf, cadenceText, formOf } from "./form";
import { OUTCOME_TONE, RunsDialog } from "./RunsDialog";
import { ScheduleDialog } from "./ScheduleDialog";
import classes from "./Schedules.module.css";

function actionLabel(schedule: Schedule): string {
	return ACTIONS.find((a) => a.value === schedule.action)?.label ?? schedule.action;
}

function when(stamp: string | null): string {
	return stamp ? formatDateTime(stamp) : "none";
}

export interface SchedulesPanelProps {
	serverId: string;
	/** Show the create, edit, run and delete controls; the server checks the permissions again. */
	canEdit?: boolean;
}

/** Scheduled tasks of one server: the list with next runs, create and edit, run now, history. */
export function SchedulesPanel({ serverId, canEdit = true }: SchedulesPanelProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const query = useQuery({ queryKey: queryKeys.schedules.list(serverId), queryFn: () => schedulesApi.list(serverId) });
	const refresh = (): void => void client.invalidateQueries({ queryKey: queryKeys.schedules.list(serverId) });
	const fail = (title: string, error: unknown): void => toast({ title, description: describeError(error).message, tone: "error" });
	const toggle = useMutation({
		mutationFn: (schedule: Schedule) => schedulesApi.replace(serverId, schedule.id, { ...bodyOf(formOf(schedule)), enabled: !schedule.enabled }),
		onSuccess: refresh,
		onError: (error) => fail("Could not change the schedule", error),
	});
	const run = useMutation({
		mutationFn: (schedule: Schedule) => schedulesApi.run(serverId, schedule.id),
		onSuccess: () => {
			toast({ title: "Run started", description: "Progress shows in the Activity tab.", tone: "success" });
			refresh();
		},
		onError: (error) => fail("Could not run the schedule", error),
	});
	const remove = useMutation({
		mutationFn: (schedule: Schedule) => schedulesApi.remove(serverId, schedule.id),
		onSuccess: refresh,
		onError: (error) => {
			fail("Could not delete the schedule", error);
			throw error;
		},
	});

	const defaultTz = query.data?.default_tz ?? "UTC";
	const atLimit = query.data !== undefined && query.data.items.length >= query.data.limit;
	return (
		<Section
			title="Scheduled tasks"
			flush
			actions={
				canEdit ? (
					<ScheduleDialog
						serverId={serverId}
						defaultTz={defaultTz}
						trigger={
							<Button startIcon={<MdAdd aria-hidden="true" />} disabled={query.isPending || atLimit}>
								New schedule
							</Button>
						}
					/>
				) : null
			}
		>
			{query.isPending ? (
				<div role="status" aria-label="Loading scheduled tasks">
					<Skeleton shape="block" />
				</div>
			) : query.isError ? (
				<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} retryPending={query.isFetching} />
			) : (
				<SimpleTable
					caption="Scheduled tasks"
					rows={query.data.items}
					rowKey={(schedule) => schedule.id}
					empty={
						<EmptyState
							level={3}
							title="No scheduled tasks"
							description="Restart, back up, update or run a command on a schedule, with an in-game warning ahead of it."
						/>
					}
					columns={[
						{
							id: "name",
							header: "Name",
							primary: true,
							cell: (schedule) => (
								<>
									{schedule.name}
									<Text as="div" tone="muted" size="sm">
										{actionLabel(schedule)}
									</Text>
									{schedule.disabled_reason ? (
										<Text as="div" tone="muted" size="sm">
											Disabled: {schedule.disabled_reason}
										</Text>
									) : null}
								</>
							),
						},
						{ id: "when", header: "When", cell: (schedule) => cadenceText(schedule) },
						{ id: "next", header: "Next run", cell: (schedule) => (schedule.enabled ? when(schedule.next_run_at) : "off") },
						{
							id: "last",
							header: "Last run",
							cell: (schedule) => (
								<div className={classes.lastRun}>
									<span>
										{schedule.last_outcome ? (
											<Badge tone={OUTCOME_TONE[schedule.last_outcome] ?? "neutral"}>{schedule.last_outcome}</Badge>
										) : null}
									</span>
									<span>{when(schedule.last_run_at)}</span>
								</div>
							),
						},
						{
							id: "enabled",
							header: "Enabled",
							cell: (schedule) =>
								canEdit && schedule.params !== null ? (
									<Switch
										label={`Enable ${schedule.name}`}
										hideLabel
										checked={schedule.enabled}
										onCheckedChange={() => toggle.mutate(schedule)}
									/>
								) : schedule.enabled ? (
									"Yes"
								) : (
									"No"
								),
						},
						{
							id: "actions",
							header: "Actions",
							hideHeader: true,
							align: "end",
							nowrap: true,
							cell: (schedule) => (
								<Stack direction="row" gap="sm">
									<RunsDialog
										serverId={serverId}
										scheduleId={schedule.id}
										name={schedule.name}
										trigger={
											<Button intent="neutral" aria-label={`Runs of ${schedule.name}`}>
												Runs
											</Button>
										}
									/>
									{canEdit && schedule.params !== null ? (
										<>
											<Button
												intent="neutral"
												pending={run.isPending && run.variables?.id === schedule.id}
												onClick={() => run.mutate(schedule)}
												aria-label={`Run now for ${schedule.name}`}
											>
												Run now
											</Button>
											<ScheduleDialog
												serverId={serverId}
												schedule={schedule}
												defaultTz={defaultTz}
												trigger={
													<Button intent="neutral" aria-label={`Edit ${schedule.name}`}>
														Edit
													</Button>
												}
											/>
											<ConfirmDestructive
												trigger={
													<Button intent="error" aria-label={`Delete ${schedule.name}`}>
														Delete
													</Button>
												}
												targetName={schedule.name}
												verb="Delete"
												consequences="The schedule and its run history are removed. Runs already started continue."
												onConfirm={() => remove.mutateAsync(schedule)}
											/>
										</>
									) : null}
								</Stack>
							),
						},
					]}
				/>
			)}
		</Section>
	);
}
