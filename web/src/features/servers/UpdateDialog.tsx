import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Stack } from "@/components/layout";
import { Alert, AlertDialog, Switch, useToast } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { backupsApi, type Game, type Server, serversApi } from "./api";
import { useFailureToast } from "./notify";

export interface UpdateDialogProps {
	server: Server;
	game: Game | undefined;
	players: number | null;
	open: boolean;
	onOpenChange: (open: boolean) => void;
}

/** Pre-flight for an install or update: who is online, whether a backup is taken, and file validation for Steam games. */
export function UpdateDialog({ server, game, players, open, onOpenChange }: UpdateDialogProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const installing = server.actual_state === "not_installed";
	const settings = useQuery({
		queryKey: queryKeys.servers.backupSettings(server.id),
		queryFn: () => backupsApi.settings(server.id),
		enabled: open && !installing,
		retry: false,
	});
	const [backup, setBackup] = useState(true);
	const [validate, setValidate] = useState(false);
	const automatic = settings.data?.pre_update === true;

	const run = useMutation({
		mutationFn: async () => {
			if (installing) {
				await serversApi.install(server.id);
				return;
			}
			if (backup && !automatic && settings.data) {
				await backupsApi.create(server.id, "Before update");
			}
			await serversApi.update(server.id, validate);
		},
		onSuccess: () => {
			toast({ title: installing ? "Install started" : "Update started", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.activity(server.id) });
			void client.invalidateQueries({ queryKey: queryKeys.servers.backups(server.id) });
			onOpenChange(false);
		},
		onError: (error) => fail(installing ? "Could not start the install" : "Could not start the update", error),
	});

	const title = installing ? `Install ${server.name}?` : `Update ${server.name}?`;
	return (
		<AlertDialog
			open={open}
			onOpenChange={onOpenChange}
			title={title}
			description={
				installing
					? "The game files are downloaded to the host. Progress shows in the Activity tab."
					: `Installed ${server.build_version || "unknown"}, newest ${server.available_version || "unknown"}. Progress shows in the Activity tab.`
			}
			actionLabel={installing ? "Install" : "Update"}
			actionPending={run.isPending}
			onAction={() => run.mutate()}
		>
			<Stack>
				{players !== null && players > 0 ? (
					<Alert tone="warning" role="alert">
						{players} {players === 1 ? "player is" : "players are"} online and may be disconnected.
					</Alert>
				) : null}
				{installing ? null : automatic ? (
					<p>A backup is taken automatically before the update.</p>
				) : settings.data ? (
					<Switch label="Take a backup first (recommended)" checked={backup} onCheckedChange={setBackup} />
				) : null}
				{!installing && game?.source_kind === "steam" ? (
					<Switch label="Verify game files while updating" checked={validate} onCheckedChange={setValidate} />
				) : null}
			</Stack>
		</AlertDialog>
	);
}
