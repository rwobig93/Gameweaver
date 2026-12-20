import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Badge, Button, ConfirmDestructive, ErrorState, SectionHeader, Skeleton } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { usersApi } from "./api";
import { statusOf } from "./columns";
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

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	const { user, manageable } = query.data;
	const person = user.kind === "user";
	const status = statusOf(user);

	return (
		<div className={classes.page}>
			<div className={classes.row}>
				<h1>{user.display_name}</h1>
				<Link to="/admin/users">Back to users</Link>
			</div>
			<section className={classes.section} aria-label="Account">
				<p>
					<code>{user.username}</code> <Badge tone={status === "active" ? "success" : "warning"}>{status}</Badge>{" "}
					{person ? null : <Badge tone="neutral">Service account</Badge>} {user.admin ? <Badge tone="warning">Admin</Badge> : null}{" "}
					{user.mfa_enabled ? <Badge tone="info">MFA enrolled</Badge> : null}
				</p>
				<p className={classes.hint}>
					{user.email ? `${user.email}${user.email_verified ? "" : " (not confirmed)"}` : "No email address"} - created {formatDate(user.created_at)}
				</p>
				{manageable ? null : (
					<p className={classes.hint} role="note">
						This account holds permissions you do not hold, so you can look at it but not change it.
					</p>
				)}
			</section>

			<section className={classes.section} aria-label="Roles">
				<SectionHeader title="Roles" level={3} />
				<fieldset className={classes.checks} disabled={!manageable || assign.isPending}>
					<legend className="gw-sr-only">Roles of {user.display_name}</legend>
					{(roles.data ?? []).map((role) => {
						const hidden = role.id === ADMIN_ROLE_ID && !actorIsAdmin;
						return (
							<label key={role.id} className={classes.check}>
								<input
									type="checkbox"
									checked={user.roles.includes(role.id)}
									disabled={hidden}
									onChange={(event) => assign.mutate({ roleId: role.id, on: event.target.checked })}
								/>
								<span>
									{role.name} {hidden ? <span className={classes.muted}>(Admins only)</span> : null}
								</span>
							</label>
						);
					})}
				</fieldset>
				<ActionError error={assign.error} />
			</section>

			{manageable ? (
				<section className={classes.section} aria-label="Access">
					<SectionHeader title="Access" level={3} />
					<div className={classes.actions}>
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
							<Button pending={disabled.isPending} onClick={() => disabled.mutate(false)}>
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
					</div>
					<ActionError error={disabled.error ?? resetMfa.error} />
				</section>
			) : null}

			{person || !manageable ? null : <ServiceAccountTokens accountId={user.id} />}
		</div>
	);
}
