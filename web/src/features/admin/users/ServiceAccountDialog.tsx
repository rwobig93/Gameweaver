import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Button, Dialog, TextField } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { usersApi } from "./api";

/** Creates a service account; roles and tokens are set on its page. */
export function ServiceAccountDialog() {
	const queryClient = useQueryClient();
	const navigate = useNavigate();
	const [open, setOpen] = useState(false);
	const [username, setUsername] = useState("");
	const [displayName, setDisplayName] = useState("");
	const create = useMutation({
		mutationFn: () => usersApi.createServiceAccount(username.trim(), displayName.trim()),
		onSuccess: async (account) => {
			await queryClient.invalidateQueries({ queryKey: queryKeys.admin.users() });
			setOpen(false);
			void navigate({ to: "/admin/users/$userId", params: { userId: account.id } });
		},
	});
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		create.mutate();
	};
	return (
		<Dialog
			open={open}
			onOpenChange={setOpen}
			trigger={<Button intent="neutral">New service account</Button>}
			title="New service account"
			description="A service account signs in with API tokens only. Give it a role afterwards, then issue a token."
		>
			<form onSubmit={submit} className={classes.form}>
				<TextField
					label="Username"
					required
					autoComplete="off"
					value={username}
					onChange={(event) => setUsername(event.target.value)}
					hint="2 to 64 letters, digits, dots, dashes or underscores"
				/>
				<TextField label="Display name" autoComplete="off" value={displayName} onChange={(event) => setDisplayName(event.target.value)} />
				<ActionError error={create.error} />
				<div className={classes.between}>
					<Button type="submit" variant="filled" pending={create.isPending} disabled={username.trim() === ""}>
						Create
					</Button>
				</div>
			</form>
		</Dialog>
	);
}
