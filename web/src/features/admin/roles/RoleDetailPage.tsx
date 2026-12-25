import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { ActionBar, Section } from "@/components/layout";
import { Alert, Badge, Button, ConfirmDestructive, ErrorState, Skeleton, Switch, Text, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { ActionError } from "../ActionError";
import { AdminPage } from "../AdminPage";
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
		<AdminPage
			title={role.name}
			width="form"
			meta={
				<>
					{role.builtin ? <Badge tone="neutral">Built-in</Badge> : <Badge tone="primary">Custom</Badge>}
					{role.admin ? <Badge tone="warning">Every permission</Badge> : null}
				</>
			}
		>
			<Section title="Details">
				{role.admin ? <Alert role="note">The Admin role holds every permission and cannot be edited.</Alert> : null}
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
						<Text tone="muted" size="sm">
							People holding the role must enroll an authenticator app at their next request. Off by default, including for Admin.
						</Text>
					</div>
				) : role.require_mfa ? (
					<Text tone="muted" size="sm">
						Holders of this role must enroll MFA. Only Admins change this.
					</Text>
				) : null}
			</Section>
			{role.admin ? null : (
				<Section title="Permissions">
					<PermissionChecklist
						label="Permissions"
						selected={verbs}
						onChange={setVerbs}
						readOnly={!editable}
						{...(actorIsAdmin ? {} : { editableVerbs: actorVerbs })}
					/>
				</Section>
			)}
			<ActionError error={save.error ?? remove.error} />
			{canManage ? (
				<ActionBar sticky>
					<Button variant="filled" pending={save.isPending} onClick={() => save.mutate()}>
						Save
					</Button>
				</ActionBar>
			) : null}
			{canManage && !role.builtin ? (
				<Section title="Danger zone" tone="error">
					<Text tone="muted" size="sm">
						Accounts holding the role lose its permissions.
					</Text>
					<div>
						<ConfirmDestructive
							targetName={role.name}
							verb="Delete"
							consequences="Accounts holding the role lose its permissions."
							onConfirm={() => remove.mutateAsync()}
							trigger={<Button intent="error">Delete role</Button>}
						/>
					</div>
				</Section>
			) : null}
		</AdminPage>
	);
}

/** One role: name, description, MFA requirement and a grouped permission checklist. */
export function RoleDetailPage(props: RoleDetailPageProps) {
	const query = useQuery({ queryKey: queryKeys.admin.role(props.roleId), queryFn: () => rolesApi.get(props.roleId), retry: false, staleTime: 0 });
	if (query.isPending || query.isError) {
		const error = query.isError ? describeError(query.error) : null;
		return (
			<AdminPage title="Role" width="form">
				{error ? (
					<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
				) : (
					<Skeleton shape="block" />
				)}
			</AdminPage>
		);
	}
	return <RoleEditor key={`${query.data.id}:${query.data.version}`} {...props} role={query.data} />;
}
