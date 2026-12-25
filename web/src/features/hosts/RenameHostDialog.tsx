import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { MdEdit } from "react-icons/md";
import { Stack } from "@/components/layout";
import { Alert, Button, Dialog, DialogClose, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type HostDetail, hostsApi } from "./api";

/** Longest host name the server accepts. */
const MAX_NAME = 128;

/** Renames a host; the name is only a label, the host's identity does not change. */
export function RenameHostDialog({ host }: { host: Pick<HostDetail, "id" | "name"> }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [open, setOpen] = useState(false);
	const [name, setName] = useState(host.name);
	const [serverError, setServerError] = useState<string | null>(null);
	const trimmed = name.trim();
	const error = trimmed === "" ? "Enter a name" : trimmed.length > MAX_NAME ? `At most ${MAX_NAME} characters` : undefined;

	const rename = useMutation({
		mutationFn: () => hostsApi.rename(host.id, trimmed),
		onSuccess: (updated) => {
			client.setQueryData(queryKeys.hosts.detail(host.id), updated);
			void client.invalidateQueries({ queryKey: queryKeys.hosts.lists() });
			toast({ title: "Host renamed", tone: "success" });
			setOpen(false);
		},
		onError: (failure) => setServerError(describeError(failure).message),
	});

	return (
		<Dialog
			open={open}
			onOpenChange={(next) => {
				if (next) {
					setName(host.name);
				}
				setServerError(null);
				setOpen(next);
			}}
			trigger={
				<Button intent="neutral" startIcon={<MdEdit aria-hidden="true" />}>
					Rename
				</Button>
			}
			title="Rename host"
			description="The name is a label for people; it does not change how the host connects."
		>
			<form
				onSubmit={(event) => {
					event.preventDefault();
					if (!error && trimmed !== host.name) {
						setServerError(null);
						rename.mutate();
					}
				}}
			>
				<Stack>
					<TextField label="Name" value={name} maxLength={MAX_NAME} error={error} onChange={(event) => setName(event.target.value)} />
					{serverError ? <Alert tone="error">{serverError}</Alert> : null}
					<Stack direction="row" gap="sm">
						<Button type="submit" variant="filled" pending={rename.isPending} disabled={Boolean(error) || trimmed === host.name}>
							Rename
						</Button>
						<DialogClose asChild>
							<Button intent="neutral">Cancel</Button>
						</DialogClose>
					</Stack>
				</Stack>
			</form>
		</Dialog>
	);
}
