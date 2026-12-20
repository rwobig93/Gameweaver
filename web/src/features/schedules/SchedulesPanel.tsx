import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { MdAdd } from "react-icons/md";
import { Badge, Button, ConfirmDestructive, EmptyState, ErrorState, SectionHeader, Skeleton, Switch, useToast } from "@/components/ui";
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
		<div className={classes.stack}>
			<SectionHeader
				title="Scheduled tasks"
				level={2}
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
			/>
			{query.isPending ? (
				<div role="status" aria-label="Loading scheduled tasks">
					<Skeleton shape="block" />
				</div>
			) : query.isError ? (
				<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} retryPending={query.isFetching} />
			) : query.data.items.length === 0 ? (
				<EmptyState
					title="No scheduled tasks"
					description="Restart, back up, update or run a command on a schedule, with an in-game warning ahead of it."
				/>
			) : (
				<div className={classes.tableWrap}>
					<table className={classes.table}>
						<caption className="gw-sr-only">Scheduled tasks</caption>
						<thead>
							<tr>
								<th scope="col">Name</th>
								<th scope="col">When</th>
								<th scope="col">Next run</th>
								<th scope="col">Last run</th>
								<th scope="col">
									<span className="gw-sr-only">Actions</span>
								</th>
							</tr>
						</thead>
						<tbody>
							{query.data.items.map((schedule) => (
								<tr key={schedule.id}>
									<th scope="row">
										{schedule.name}
										<div className={classes.muted}>{actionLabel(schedule)}</div>
										{schedule.disabled_reason ? <div className={classes.muted}>Disabled: {schedule.disabled_reason}</div> : null}
									</th>
									<td>{cadenceText(schedule)}</td>
									<td>{schedule.enabled ? when(schedule.next_run_at) : "off"}</td>
									<td>
										{schedule.last_outcome ? (
											<Badge tone={OUTCOME_TONE[schedule.last_outcome] ?? "neutral"}>{schedule.last_outcome}</Badge>
										) : null}{" "}
										{when(schedule.last_run_at)}
									</td>
									<td>
										<div className={classes.row}>
											{canEdit && schedule.params !== null ? (
												<Switch
													label={`Enable ${schedule.name}`}
													checked={schedule.enabled}
													onCheckedChange={() => toggle.mutate(schedule)}
												/>
											) : null}
											<RunsDialog
												serverId={serverId}
												scheduleId={schedule.id}
												name={schedule.name}
												trigger={
													<Button intent="secondary" aria-label={`Runs of ${schedule.name}`}>
														Runs
													</Button>
												}
											/>
											{canEdit && schedule.params !== null ? (
												<>
													<Button
														intent="secondary"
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
															<Button intent="secondary" aria-label={`Edit ${schedule.name}`}>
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
										</div>
									</td>
								</tr>
							))}
						</tbody>
					</table>
				</div>
			)}
		</div>
	);
}
