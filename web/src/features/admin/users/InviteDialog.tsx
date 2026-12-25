import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { Button, CheckboxGroup, Dialog, TextField, useToast } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { usersApi } from "./api";
import { ADMIN_ROLE_ID } from "./constants";

export interface InviteDialogProps {
	/** Admins learn from the session that SMTP is unverified; other accounts find out from the server's answer. */
	smtpRequired: boolean;
	actorIsAdmin: boolean;
}

/** Invites an address by email with the roles the new account receives. */
export function InviteDialog({ smtpRequired, actorIsAdmin }: InviteDialogProps) {
	const queryClient = useQueryClient();
	const { toast } = useToast();
	const [open, setOpen] = useState(false);
	const [email, setEmail] = useState("");
	const [roles, setRoles] = useState<string[]>([]);
	const available = useQuery({ queryKey: queryKeys.admin.roles(), queryFn: () => usersApi.roles(), retry: false, enabled: open });
	const invite = useMutation({
		mutationFn: () => usersApi.invite(email.trim(), roles),
		onSuccess: async (sent) => {
			toast({ title: "Invitation sent", description: `An email is on its way to ${sent.email}.`, tone: "success" });
			setOpen(false);
			setEmail("");
			setRoles([]);
			await queryClient.invalidateQueries({ queryKey: queryKeys.admin.invitations() });
		},
	});
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		invite.mutate();
	};

	return (
		<>
			<Button variant="filled" disabled={smtpRequired} onClick={() => setOpen(true)}>
				Invite user
			</Button>
			<Dialog open={open} onOpenChange={setOpen} title="Invite a user" description="They receive a link to choose a username and password.">
				<form onSubmit={submit} className={classes.form}>
					<TextField
						label="Email address"
						type="email"
						required
						autoComplete="off"
						value={email}
						onChange={(event) => setEmail(event.target.value)}
					/>
					<CheckboxGroup
						label="Roles"
						value={roles}
						onChange={setRoles}
						options={(available.data ?? [])
							.filter((role) => actorIsAdmin || role.id !== ADMIN_ROLE_ID)
							.map((role) => ({ value: role.id, label: role.name }))}
					/>
					<ActionError error={invite.error} />
					<div className={classes.between}>
						<Button type="submit" variant="filled" pending={invite.isPending} disabled={email.trim() === ""}>
							Send invitation
						</Button>
					</div>
				</form>
			</Dialog>
		</>
	);
}
