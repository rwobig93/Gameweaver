import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Stack } from "@/components/layout";
import { AlertDialog, Switch, Text, TextField } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { backupsApi, type Server } from "./api";

export interface DeleteServerDialogProps {
	server: Server;
	open: boolean;
	onOpenChange: (open: boolean) => void;
	/** Resolve to close the dialog; reject to keep it open. */
	onDelete: (deleteBackups: boolean) => Promise<void>;
}

/** Type-to-confirm delete that names the server's backups and keeps them unless asked. */
export function DeleteServerDialog({ server, open, onOpenChange, onDelete }: DeleteServerDialogProps) {
	const [typed, setTyped] = useState("");
	const [alsoBackups, setAlsoBackups] = useState(false);
	const [pending, setPending] = useState(false);
	const backups = useQuery({ queryKey: queryKeys.servers.backups(server.id), queryFn: () => backupsApi.list(server.id), enabled: open, retry: false });
	const count = backups.data?.length ?? null;

	const change = (next: boolean): void => {
		if (!next) {
			setTyped("");
			setAlsoBackups(false);
		}
		onOpenChange(next);
	};

	const confirm = async (): Promise<void> => {
		setPending(true);
		try {
			await onDelete(alsoBackups);
			change(false);
		} catch {
			// The handler reports the failure; the dialog stays open for a retry
		} finally {
			setPending(false);
		}
	};

	return (
		<AlertDialog
			open={open}
			onOpenChange={change}
			title={`Delete ${server.name}?`}
			description="The server is stopped and its files are removed from the host. This cannot be undone."
			actionLabel="Delete"
			actionIntent="error"
			actionDisabled={typed !== server.name}
			actionPending={pending}
			onAction={() => void confirm()}
		>
			<Stack>
				<TextField
					label={`Type ${server.name} to confirm`}
					value={typed}
					onChange={(event) => setTyped(event.target.value)}
					autoComplete="off"
					spellCheck={false}
				/>
				{count === 0 ? (
					<Text tone="muted">This server has no backups.</Text>
				) : (
					<>
						<Switch
							label={count === null ? "Also delete its backups" : `Also delete ${count} ${count === 1 ? "backup" : "backups"}`}
							checked={alsoBackups}
							onCheckedChange={setAlsoBackups}
						/>
						<Text tone="muted">
							{alsoBackups ? "The backups are deleted with the server." : "The backups are kept and can still be downloaded."}
						</Text>
					</>
				)}
			</Stack>
		</AlertDialog>
	);
}
