import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { MdAdd, MdDownload } from "react-icons/md";
import { SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import {
	Badge,
	type BadgeTone,
	Button,
	ConfirmDestructive,
	Dialog,
	DialogClose,
	EmptyState,
	ErrorState,
	Skeleton,
	Switch,
	Text,
	TextField,
	useToast,
} from "@/components/ui";
import { formatBytes } from "@/features/metrics/format";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDateTime } from "@/lib/format/dateTime";
import { type Backup, type BackupSettings, backupsApi, type Server } from "../api";
import { isStopped } from "../connect";
import { useFailureToast } from "../notify";
import classes from "../Servers.module.css";

const STATUS_TONE: Record<string, BadgeTone> = { pending: "info", ready: "success", failed: "error", deleting: "warning" };
const KIND_LABEL: Record<string, string> = { manual: "Manual", scheduled: "Scheduled", pre_update: "Before update" };

function CreateBackup({ serverId, disabled }: { serverId: string; disabled: boolean }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [open, setOpen] = useState(false);
	const [note, setNote] = useState("");
	const create = useMutation({
		mutationFn: () => backupsApi.create(serverId, note.trim()),
		onSuccess: () => {
			toast({ title: "Backup started", description: "It shows as pending until the host wrote it.", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.backups(serverId) });
			setNote("");
			setOpen(false);
		},
		onError: (error) => fail("Could not start the backup", error),
	});
	return (
		<Dialog
			open={open}
			onOpenChange={setOpen}
			title="Back up now"
			description="The host archives the server's save and configuration files. Manual backups are never deleted by retention."
			trigger={
				<Button startIcon={<MdAdd aria-hidden="true" />} disabled={disabled}>
					Back up now
				</Button>
			}
			footer={
				<>
					<DialogClose asChild>
						<Button intent="neutral">Cancel</Button>
					</DialogClose>
					<Button variant="filled" pending={create.isPending} onClick={() => create.mutate()}>
						Start backup
					</Button>
				</>
			}
		>
			<TextField label="Note (optional)" value={note} maxLength={512} onChange={(event) => setNote(event.target.value)} />
		</Dialog>
	);
}

function Schedule({ serverId }: { serverId: string }) {
	const query = useQuery({ queryKey: queryKeys.servers.backupSettings(serverId), queryFn: () => backupsApi.settings(serverId), retry: false });
	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		return <ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} />;
	}
	return <ScheduleForm key={JSON.stringify(query.data)} serverId={serverId} settings={query.data} />;
}

function ScheduleForm({ serverId, settings }: { serverId: string; settings: BackupSettings }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [cron, setCron] = useState(settings.cron ?? "");
	const [keep, setKeep] = useState(String(settings.keep_last));
	const [preUpdate, setPreUpdate] = useState(settings.pre_update);
	const save = useMutation({
		mutationFn: () => backupsApi.saveSettings(serverId, { cron: cron.trim() === "" ? null : cron.trim(), keep_last: Number(keep), pre_update: preUpdate }),
		onSuccess: (saved) => {
			client.setQueryData(queryKeys.servers.backupSettings(serverId), saved);
			toast({ title: "Backup schedule saved", tone: "success" });
		},
		onError: (error) => fail("Could not save the schedule", error),
	});
	const keepValid = /^\d{1,4}$/.test(keep) && Number(keep) >= 1 && Number(keep) <= 1000;
	return (
		<form
			aria-label="Backup schedule"
			onSubmit={(event) => {
				event.preventDefault();
				save.mutate();
			}}
		>
			<Stack>
				<div className={classes.fields}>
					<TextField
						label="Schedule (cron)"
						hint="Five fields, for example 0 4 * * * for 04:00 every day. Empty turns scheduled backups off."
						value={cron}
						onChange={(event) => setCron(event.target.value)}
						spellCheck={false}
					/>
					<TextField
						label="Scheduled backups to keep"
						inputMode="numeric"
						value={keep}
						error={keepValid ? undefined : "Enter a number from 1 to 1000"}
						onChange={(event) => setKeep(event.target.value)}
					/>
				</div>
				<Switch label="Back up before every update" checked={preUpdate} onCheckedChange={setPreUpdate} />
				<Text tone="muted">
					Next scheduled backup: {settings.next_run_at ? formatDateTime(settings.next_run_at) : "none"}. Last:{" "}
					{settings.last_run_at ? formatDateTime(settings.last_run_at) : "never"}.
				</Text>
				<div>
					<Button type="submit" pending={save.isPending} disabled={!keepValid}>
						Save schedule
					</Button>
				</div>
			</Stack>
		</form>
	);
}

/** Backups of one server: take one now, restore, download, delete and the schedule. */
export function BackupsTab({ server, canWrite }: { server: Server; canWrite: boolean }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const query = useQuery({ queryKey: queryKeys.servers.backups(server.id), queryFn: () => backupsApi.list(server.id) });
	const refresh = (): void => void client.invalidateQueries({ queryKey: queryKeys.servers.backups(server.id) });
	const restore = useMutation({
		mutationFn: (backup: Backup) => backupsApi.restore(backup.id, server.id),
		onSuccess: () => {
			toast({ title: "Restore started", description: "Progress shows in the Activity tab.", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.activity(server.id) });
		},
		onError: (error) => {
			fail("Could not restore the backup", error);
			throw error;
		},
	});
	const remove = useMutation({
		mutationFn: (backup: Backup) => backupsApi.remove(backup.id),
		onSuccess: refresh,
		onError: (error) => {
			fail("Could not delete the backup", error);
			throw error;
		},
	});

	return (
		<Stack gap="lg">
			<Section title="Backups" flush actions={canWrite ? <CreateBackup serverId={server.id} disabled={server.deleting} /> : null}>
				{query.isPending ? (
					<div role="status" aria-label="Loading backups">
						<Skeleton shape="block" />
					</div>
				) : query.isError ? (
					<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} retryPending={query.isFetching} />
				) : (
					<SimpleTable
						caption={`Backups of ${server.name}`}
						rows={query.data}
						rowKey={(backup) => backup.id}
						empty={
							<EmptyState
								level={3}
								title="No backups yet"
								description={canWrite ? "Take a backup now or set a schedule below." : "Nothing has been backed up."}
							/>
						}
						columns={[
							{ id: "taken", header: "Taken", primary: true, cell: (backup) => formatDateTime(backup.created_at) },
							{ id: "kind", header: "Kind", cell: (backup) => KIND_LABEL[backup.kind] ?? backup.kind },
							{
								id: "status",
								header: "Status",
								cell: (backup) => (
									<>
										<Badge tone={STATUS_TONE[backup.status] ?? "neutral"}>{backup.status}</Badge>
										{backup.error ? (
											<Text as="span" tone="muted">
												{" "}
												{backup.error}
											</Text>
										) : null}
										{backup.skipped_total > 0 ? (
											<Text as="span" tone="muted">
												{" "}
												{backup.skipped_total} entries left out
											</Text>
										) : null}
										{backup.unsent.length > 0 ? (
											<Text as="span" tone="warning">
												{" "}
												The game did not get {backup.unsent.map((unsent) => unsent.command).join(", ")}, so the latest changes may be
												missing
											</Text>
										) : null}
									</>
								),
							},
							{ id: "size", header: "Size", cell: (backup) => (backup.status === "ready" ? formatBytes(backup.size) : "-") },
							{ id: "note", header: "Note", cell: (backup) => backup.note },
							{
								id: "actions",
								header: "Actions",
								hideHeader: true,
								align: "end",
								cell: (backup) => {
									const when = formatDateTime(backup.created_at);
									return (
										<Stack direction="row" gap="sm">
											{backup.status === "ready" ? (
												<Button asChild intent="neutral" startIcon={<MdDownload aria-hidden="true" />}>
													<a href={backupsApi.downloadUrl(backup.id)} download aria-label={`Download backup from ${when}`}>
														Download
													</a>
												</Button>
											) : null}
											{canWrite && backup.status === "ready" ? (
												<ConfirmDestructive
													trigger={
														<Button intent="neutral" aria-label={`Restore backup from ${when}`}>
															Restore
														</Button>
													}
													targetName={server.name}
													verb="Restore"
													consequences={
														isStopped(server)
															? "The backed-up files replace the current ones on the host. The host checks the archive first."
															: "The server is stopped, the backed-up files replace the current ones, and it starts again when it should run. Players are disconnected."
													}
													onConfirm={() => restore.mutateAsync(backup)}
												/>
											) : null}
											{canWrite && backup.status !== "deleting" ? (
												<ConfirmDestructive
													trigger={
														<Button intent="error" aria-label={`Delete backup from ${when}`}>
															Delete
														</Button>
													}
													targetName={`the backup from ${when}`}
													verb="Delete"
													consequences="The archive is removed from the host. This cannot be undone."
													onConfirm={() => remove.mutateAsync(backup)}
												/>
											) : null}
										</Stack>
									);
								},
							},
						]}
					/>
				)}
			</Section>
			{canWrite ? (
				<Section title="Schedule">
					<Schedule serverId={server.id} />
				</Section>
			) : null}
		</Stack>
	);
}
