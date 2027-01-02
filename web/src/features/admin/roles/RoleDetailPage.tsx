import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { CollapsibleSection, FilterItem, PageFilterBar, PageFilterScope, useHiddenChanges, usePageFilter, useSectionState } from "@/components/filter";
import { ActionBar } from "@/components/layout";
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
	const filter = usePageFilter();
	const sections = useSectionState("admin-role");
	const hiddenChanges = useHiddenChanges(filter);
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
			<PageFilterScope filter={filter} sections={sections}>
				<PageFilterBar filter={filter} sections={sections} />
				<CollapsibleSection id="role-details" title="Details">
					{role.admin ? <Alert role="note">The Admin role holds every permission and cannot be edited.</Alert> : null}
					<FilterItem terms={["Name", name]} changed={name !== role.name}>
						<TextField
							label="Name"
							value={name}
							maxLength={64}
							disabled={!editable || role.builtin}
							onChange={(event) => setName(event.target.value)}
						/>
					</FilterItem>
					<FilterItem terms={["Description", description]} changed={description !== role.description}>
						<TextField
							label="Description"
							value={description}
							maxLength={256}
							disabled={!canManage}
							onChange={(event) => setDescription(event.target.value)}
						/>
					</FilterItem>
					{actorIsAdmin ? (
						<FilterItem
							terms={[
								"Require MFA for holders of this role",
								"require_mfa",
								"People holding the role must enroll an authenticator app at their next request",
								requireMfa ? "on" : "off",
							]}
							changed={requireMfa !== role.require_mfa}
						>
							<Switch label="Require MFA for holders of this role" checked={requireMfa} onCheckedChange={setRequireMfa} />
							<Text tone="muted" size="sm">
								People holding the role must enroll an authenticator app at their next request. Off by default, including for Admin.
							</Text>
						</FilterItem>
					) : role.require_mfa ? (
						<Text tone="muted" size="sm">
							Holders of this role must enroll MFA. Only Admins change this.
						</Text>
					) : null}
				</CollapsibleSection>
				{role.admin ? null : (
					<CollapsibleSection id="role-permissions" title="Permissions">
						<PermissionChecklist
							label="Permissions"
							savedVerbs={role.verbs}
							selected={verbs}
							onChange={setVerbs}
							readOnly={!editable}
							{...(actorIsAdmin ? {} : { editableVerbs: actorVerbs })}
						/>
					</CollapsibleSection>
				)}
				<ActionError error={save.error ?? remove.error} />
				{canManage ? (
					<ActionBar sticky status={hiddenChanges > 0 ? `Unsaved changes, ${hiddenChanges} hidden` : undefined}>
						<Button variant="filled" pending={save.isPending} onClick={() => save.mutate()}>
							Save
						</Button>
					</ActionBar>
				) : null}
				{canManage && !role.builtin ? (
					<CollapsibleSection id="role-danger" title="Danger zone" tone="error" searchContent>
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
					</CollapsibleSection>
				) : null}
			</PageFilterScope>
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
