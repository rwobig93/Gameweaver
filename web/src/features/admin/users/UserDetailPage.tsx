import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { KeyValueList } from "@/components/data";
import { CollapsibleSection, FilterItem, PageFilterBar, PageFilterScope, usePageFilter, useSectionState } from "@/components/filter";
import { Stack } from "@/components/layout";
import { Alert, Badge, Button, Checkbox, CheckboxGroup, ConfirmDestructive, ErrorState, Skeleton } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
import { AdminPage } from "../AdminPage";
import { usersApi } from "./api";
import { STATUS_LABEL, statusOf } from "./columns";
import { ADMIN_ROLE_ID } from "./constants";
import { ResetPasswordDialog } from "./ResetPasswordDialog";
import { ServiceAccountTokens } from "./ServiceAccountTokens";

export interface UserDetailPageProps {
	userId: string;
	/** The signed-in account's id, which cannot disable itself. */
	selfId: string;
	actorIsAdmin: boolean;
	smtpRequired: boolean;
}

/** One account: roles, access actions (reset password, reset MFA, disable) and, for service accounts, tokens. */
export function UserDetailPage({ userId, selfId, actorIsAdmin, smtpRequired }: UserDetailPageProps) {
	const queryClient = useQueryClient();
	const query = useQuery({ queryKey: queryKeys.admin.user(userId), queryFn: () => usersApi.get(userId), retry: false, staleTime: 0 });
	const roles = useQuery({ queryKey: queryKeys.admin.roles(), queryFn: () => usersApi.roles(), retry: false });
	const refresh = async (): Promise<void> => {
		await queryClient.invalidateQueries({ queryKey: queryKeys.admin.users() });
	};
	const assign = useMutation({
		mutationFn: ({ roleId, on }: { roleId: string; on: boolean }) => (on ? usersApi.assignRole(userId, roleId) : usersApi.unassignRole(userId, roleId)),
		onSettled: refresh,
	});
	const disabled = useMutation({ mutationFn: (value: boolean) => usersApi.setDisabled(userId, value), onSettled: refresh });
	const resetMfa = useMutation({ mutationFn: () => usersApi.resetMfa(userId), onSettled: refresh });
	const filter = usePageFilter();
	const sections = useSectionState("admin-user");

	if (query.isPending || query.isError) {
		const error = query.isError ? describeError(query.error) : null;
		return (
			<AdminPage title="Account" width="form">
				{error ? (
					<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />
				) : (
					<Skeleton shape="block" />
				)}
			</AdminPage>
		);
	}
	const { user, manageable } = query.data;
	const person = user.kind === "user";
	const status = statusOf(user);

	return (
		<AdminPage
			title={user.display_name}
			width="form"
			meta={
				<>
					<Badge tone={status === "active" ? "success" : "warning"}>{STATUS_LABEL[status]}</Badge>
					{person ? null : <Badge tone="neutral">Service account</Badge>}
					{user.admin ? <Badge tone="warning">Admin</Badge> : null}
					{user.mfa_enabled ? <Badge tone="info">MFA enrolled</Badge> : null}
				</>
			}
		>
			{manageable ? null : <Alert role="note">This account holds permissions you do not hold, so you can look at it but not change it.</Alert>}
			<PageFilterScope filter={filter} sections={sections}>
				<PageFilterBar filter={filter} sections={sections} />
				<CollapsibleSection id="user-details" title="Details" searchContent>
					<KeyValueList
						items={[
							{ label: "Username", value: <code>{user.username}</code> },
							{ label: "Email", value: user.email ? `${user.email}${user.email_verified ? "" : " (not confirmed)"}` : "No email address" },
							{ label: "Created", value: formatDate(user.created_at) },
						]}
					/>
				</CollapsibleSection>

				<CollapsibleSection id="user-roles" title="Roles">
					<CheckboxGroup label={`Roles of ${user.display_name}`} hideLabel columns disabled={!manageable || assign.isPending}>
						{(roles.data ?? []).map((role) => {
							const hidden = role.id === ADMIN_ROLE_ID && !actorIsAdmin;
							return (
								<FilterItem
									key={role.id}
									terms={[role.name, role.description, user.roles.includes(role.id) ? "on" : "off", hidden ? "Admins only" : null]}
								>
									<Checkbox
										label={role.name}
										hint={hidden ? "Admins only" : undefined}
										checked={user.roles.includes(role.id)}
										disabled={hidden}
										onCheckedChange={(on) => assign.mutate({ roleId: role.id, on })}
									/>
								</FilterItem>
							);
						})}
					</CheckboxGroup>
					{assign.error ? (
						<FilterItem terms={null} error>
							<ActionError error={assign.error} />
						</FilterItem>
					) : null}
				</CollapsibleSection>

				{manageable ? (
					<CollapsibleSection id="user-access" title="Access" searchContent error={disabled.isError || resetMfa.isError}>
						<Stack direction="row" gap="sm">
							{person ? <ResetPasswordDialog user={user} smtpRequired={smtpRequired} /> : null}
							{person && user.mfa_enabled ? (
								<ConfirmDestructive
									targetName={user.username}
									verb="Reset MFA"
									consequences="The authenticator and recovery codes are removed and the account is signed out everywhere."
									onConfirm={() => resetMfa.mutateAsync()}
									trigger={<Button intent="warning">Reset MFA</Button>}
								/>
							) : null}
							{user.disabled ? (
								<Button intent="neutral" pending={disabled.isPending} onClick={() => disabled.mutate(false)}>
									Enable account
								</Button>
							) : user.id === selfId ? null : (
								<ConfirmDestructive
									targetName={user.username}
									verb="Disable"
									consequences="The account is signed out everywhere, its API tokens are revoked and open live connections close. Revoked tokens do not return when it is enabled again."
									onConfirm={() => disabled.mutateAsync(true)}
									trigger={<Button intent="error">Disable account</Button>}
								/>
							)}
						</Stack>
						<ActionError error={disabled.error ?? resetMfa.error} />
					</CollapsibleSection>
				) : null}

				{person || !manageable ? null : <ServiceAccountTokens accountId={user.id} />}
			</PageFilterScope>
		</AdminPage>
	);
}
