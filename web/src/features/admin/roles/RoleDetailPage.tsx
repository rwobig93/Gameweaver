import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { Badge, Button, ConfirmDestructive, ErrorState, SectionHeader, Skeleton, Switch, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { type RoleView, rolesApi } from "./api";
import { PermissionChecklist } from "./PermissionChecklist";

export interface RoleDetailPageProps {
	roleId: string;
	canManage: boolean;
	actorIsAdmin: boolean;
	/** Verbs the editor holds; the others cannot be added to a role by this account. */
	actorVerbs: readonly string[];
}

function RoleEditor({ role, canManage, actorIsAdmin, actorVerbs }: Omit<RoleDetailPageProps, "roleId"> & { role: RoleView }) {
	const queryClient = useQueryClient();
	const { toast } = useToast();
	const navigate = useNavigate();
	const [name, setName] = useState(role.name);
	const [description, setDescription] = useState(role.description);
	const [verbs, setVerbs] = useState<string[]>(role.verbs);
	const [requireMfa, setRequireMfa] = useState(role.require_mfa);
	const editable = canManage && !role.admin;
	const save = useMutation({
		mutationFn: () =>
			rolesApi.update(role.id, {
				...(role.builtin ? {} : { name: name.trim() }),
				description: description.trim(),
				...(role.admin ? {} : { verbs }),
				...(actorIsAdmin ? { require_mfa: requireMfa } : {}),
				expected_version: role.version,
			}),
		onSuccess: async () => {
			toast({ title: "Role saved", tone: "success" });
			await queryClient.invalidateQueries({ queryKey: queryKeys.admin.roles() });
		},
	});
	const remove = useMutation({
		mutationFn: () => rolesApi.remove(role.id),
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: queryKeys.admin.roles() });
			void navigate({ to: "/admin/roles" });
		},
	});
	return (
		<div className={classes.page}>
			<div className={classes.row}>
				<h1>{role.name}</h1>
				<Link to="/admin/roles">Back to roles</Link>
			</div>
			<section className={classes.section} aria-label="Role">
				<p>
					{role.builtin ? <Badge tone="neutral">Built-in</Badge> : <Badge tone="primary">Custom</Badge>}{" "}
					{role.admin ? <Badge tone="warning">Every permission</Badge> : null}
				</p>
				{role.admin ? <p className={classes.hint}>The Admin role holds every permission and cannot be edited.</p> : null}
				<TextField label="Name" value={name} maxLength={64} disabled={!editable || role.builtin} onChange={(event) => setName(event.target.value)} />
				<TextField
					label="Description"
					value={description}
					maxLength={256}
					disabled={!canManage}
					onChange={(event) => setDescription(event.target.value)}
				/>
				{actorIsAdmin ? (
					<div>
						<Switch label="Require MFA for holders of this role" checked={requireMfa} onCheckedChange={setRequireMfa} />
						<p className={classes.hint}>
							People holding the role must enroll an authenticator app at their next request. Off by default, including for Admin.
						</p>
					</div>
				) : role.require_mfa ? (
					<p className={classes.hint}>Holders of this role must enroll MFA. Only Admins change this.</p>
				) : null}
			</section>
			{role.admin ? null : (
				<section className={classes.section} aria-label="Permissions">
					<SectionHeader title="Permissions" level={3} />
					<PermissionChecklist
						label="Permissions"
						selected={verbs}
						onChange={setVerbs}
						readOnly={!editable}
						{...(actorIsAdmin ? {} : { editableVerbs: actorVerbs })}
					/>
				</section>
			)}
			<ActionError error={save.error ?? remove.error} />
			{canManage ? (
				<div className={classes.actions}>
					<Button variant="filled" pending={save.isPending} onClick={() => save.mutate()}>
						Save
					</Button>
					{role.builtin ? null : (
						<ConfirmDestructive
							targetName={role.name}
							verb="Delete"
							consequences="Accounts holding the role lose its permissions."
							onConfirm={() => remove.mutateAsync()}
							trigger={<Button intent="error">Delete role</Button>}
						/>
					)}
				</div>
			) : null}
		</div>
	);
}

/** One role: name, description, MFA requirement and a grouped permission checklist. */
export function RoleDetailPage(props: RoleDetailPageProps) {
	const query = useQuery({ queryKey: queryKeys.admin.role(props.roleId), queryFn: () => rolesApi.get(props.roleId), retry: false, staleTime: 0 });
	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	return <RoleEditor key={`${query.data.id}:${query.data.version}`} {...props} role={query.data} />;
}
