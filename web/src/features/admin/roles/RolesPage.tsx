import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { ListToolbar, type SimpleColumn, SimpleTable } from "@/components/data";
import { filterTerms, matchesFilter } from "@/components/filter";
import { Badge, Button, Dialog, EmptyState, ErrorState, Skeleton, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { AdminPage } from "../AdminPage";
import { type RoleView, rolesApi } from "./api";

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
			<form onSubmit={submit} className={classes.form}>
				<TextField label="Role name" required maxLength={64} value={name} onChange={(event) => setName(event.target.value)} />
				<ActionError error={create.error} />
				<div className={classes.between}>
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
	const [text, setText] = useState("");
	const terms = filterTerms(text);
	const rows = query.data?.filter((role) =>
		matchesFilter(
			[
				role.name,
				role.description,
				role.builtin ? "Built-in" : "Custom",
				role.require_mfa ? "MFA required" : null,
				role.admin ? "Every permission" : null,
			],
			terms,
		),
	);
	return (
		<AdminPage title="Roles" actions={canManage ? <NewRoleDialog /> : null}>
			{query.isPending ? (
				<Skeleton shape="block" />
			) : query.isError ? (
				<ErrorState message={describeError(query.error).message} onRetry={() => void query.refetch()} />
			) : (
				<>
					<ListToolbar searchLabel="Search roles" text={text} onTextChange={setText} />
					<SimpleTable
						caption="Roles"
						columns={COLUMNS}
						rows={rows ?? []}
						rowKey={(role) => role.id}
						empty={
							terms.length > 0 ? (
								<EmptyState title="No roles match" description="Change or clear the search." />
							) : (
								<EmptyState title="No roles" description="Create a role to group permissions." />
							)
						}
					/>
				</>
			)}
		</AdminPage>
	);
}

const COLUMNS: SimpleColumn<RoleView>[] = [
	{
		id: "name",
		header: "Role",
		primary: true,
		cell: (role) => (
			<Link to="/admin/roles/$roleId" params={{ roleId: role.id }}>
				{role.name}
			</Link>
		),
	},
	{ id: "description", header: "Description", cell: (role) => role.description || "No description" },
	{
		id: "permissions",
		header: "Permissions",
		cell: (role) => (role.admin ? "Every permission" : role.verbs.length),
	},
	{
		id: "type",
		header: "Type",
		cell: (role) => (
			<>
				{role.builtin ? <Badge tone="neutral">Built-in</Badge> : <Badge tone="primary">Custom</Badge>}{" "}
				{role.require_mfa ? <Badge tone="info">MFA required</Badge> : null}
			</>
		),
	},
];
