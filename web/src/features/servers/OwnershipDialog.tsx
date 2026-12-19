import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Button, Dialog, DialogClose, TextField, useToast } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { type Server, serversApi } from "./api";
import { useFailureToast } from "./notify";
import classes from "./Servers.module.css";

export interface OwnershipDialogProps {
	server: Server;
	open: boolean;
	onOpenChange: (open: boolean) => void;
}

/** Hands the server to another account; the new owner gets the Admin level on it and the previous owner loses theirs. */
export function OwnershipDialog({ server, open, onOpenChange }: OwnershipDialogProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [userId, setUserId] = useState("");
	const transfer = useMutation({
		mutationFn: () => serversApi.transferOwner(server.id, userId.trim()),
		onSuccess: () => {
			toast({ title: "Ownership transferred", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.all() });
			setUserId("");
			onOpenChange(false);
		},
		onError: (error) => fail("Could not transfer ownership", error),
	});
	return (
		<Dialog
			open={open}
			onOpenChange={onOpenChange}
			title="Transfer ownership"
			description="The new owner gets the Admin level on this server and you lose yours."
			footer={
				<>
					<DialogClose asChild>
						<Button intent="secondary">Cancel</Button>
					</DialogClose>
					<Button variant="filled" pending={transfer.isPending} disabled={userId.trim() === ""} onClick={() => transfer.mutate()}>
						Transfer
					</Button>
				</>
			}
		>
			<div className={classes.stack}>
				<TextField
					label="User id of the new owner"
					value={userId}
					onChange={(event) => setUserId(event.target.value)}
					autoComplete="off"
					spellCheck={false}
				/>
			</div>
		</Dialog>
	);
}
