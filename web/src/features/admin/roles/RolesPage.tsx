import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Badge, Button, Dialog, EmptyState, ErrorState, Skeleton, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { rolesApi } from "./api";

function NewRoleDialog() {
	const queryClient = useQueryClient();
	const navigate = useNavigate();
	const [open, setOpen] = useState(false);
	const [name, setName] = useState("");
	const create = useMutation({
		mutationFn: () => rolesApi.create({ name: name.trim(), description: "", verbs: [], require_mfa: false }),
		onSuccess: async (role) => {
			await queryClient.invalidateQueries({ queryKey: queryKeys.admin.roles() });
			setOpen(false);
			setName("");
			void navigate({ to: "/admin/roles/$roleId", params: { roleId: role.id } });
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
			trigger={<Button variant="filled">New role</Button>}
			title="New role"
			description="Choose its permissions on the next page."
		>
			<form onSubmit={submit} className={classes.stack}>
				<TextField label="Role name" required maxLength={64} value={name} onChange={(event) => setName(event.target.value)} />
				<ActionError error={create.error} />
				<div className={classes.actions}>
					<Button type="submit" variant="filled" pending={create.isPending} disabled={name.trim() === ""}>
						Create
					</Button>
				</div>
			</form>
		</Dialog>
	);
}

/** Built-in and custom roles. */
export function RolesPage({ canManage }: { canManage: boolean }) {
	const query = useQuery({ queryKey: queryKeys.admin.roles(), queryFn: () => rolesApi.list(), retry: false });
	return (
		<div className={classes.page}>
			<div className={classes.row}>
				<h1>Roles</h1>
				{canManage ? <NewRoleDialog /> : null}
			</div>
			{query.isPending ? <Skeleton shape="block" /> : null}
			{query.isError ? (
				<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} />
			) : query.data && query.data.length === 0 ? (
				<EmptyState title="No roles" description="Create a role to group permissions." />
			) : (
				<ul className={classes.stack} aria-label="Roles">
					{(query.data ?? []).map((role) => (
						<li key={role.id} className={classes.section}>
							<div className={classes.row}>
								<Link to="/admin/roles/$roleId" params={{ roleId: role.id }}>
									{role.name}
								</Link>
								<span>
									{role.builtin ? <Badge tone="neutral">Built-in</Badge> : <Badge tone="primary">Custom</Badge>}{" "}
									{role.require_mfa ? <Badge tone="info">MFA required</Badge> : null}
								</span>
							</div>
							<p className={classes.hint}>
								{role.description || "No description"} - {role.admin ? "every permission" : `${role.verbs.length} permissions`}
							</p>
						</li>
					))}
				</ul>
			)}
		</div>
	);
}
