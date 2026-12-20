import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Button, Dialog, DialogClose, useToast } from "@/components/ui";
import { type PersonMatch, UserPicker } from "@/features/people";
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
	const [person, setPerson] = useState<PersonMatch | null>(null);
	const transfer = useMutation({
		mutationFn: () => serversApi.transferOwner(server.id, person?.id ?? ""),
		onSuccess: () => {
			toast({ title: "Ownership transferred", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.all() });
			void client.invalidateQueries({ queryKey: queryKeys.currency.all() });
			setPerson(null);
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
					<Button variant="filled" pending={transfer.isPending} disabled={person === null} onClick={() => transfer.mutate()}>
						Transfer
					</Button>
				</>
			}
		>
			<div className={classes.stack}>
				<UserPicker label="New owner" value={person} onChange={setPerson} />
			</div>
		</Dialog>
	);
}
