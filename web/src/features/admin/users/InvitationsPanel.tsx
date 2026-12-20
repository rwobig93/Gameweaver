import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Button, ConfirmDestructive, ErrorState, SectionHeader, Skeleton, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { usersApi } from "./api";

/** Pending invitations with resend and revoke. */
export function InvitationsPanel() {
	const queryClient = useQueryClient();
	const { toast } = useToast();
	const query = useQuery({ queryKey: queryKeys.admin.invitations(), queryFn: () => usersApi.invitations(), retry: false });
	const refresh = () => queryClient.invalidateQueries({ queryKey: queryKeys.admin.invitations() });
	const resend = useMutation({
		mutationFn: (id: string) => usersApi.resendInvitation(id),
		onSuccess: async (sent) => {
			toast({ title: "Invitation sent again", description: `The old link for ${sent.email} no longer works.`, tone: "success" });
			await refresh();
		},
	});
	const revoke = useMutation({ mutationFn: (id: string) => usersApi.revokeInvitation(id), onSuccess: refresh });

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	if (query.data.length === 0) {
		return null;
	}
	return (
		<section className={classes.section} aria-label="Pending invitations">
			<SectionHeader title="Pending invitations" level={3} />
			<ul className={classes.stack}>
				{query.data.map((invitation) => (
					<li key={invitation.id} className={classes.row}>
						<span>
							{invitation.email}{" "}
							<span className={classes.muted}>{invitation.expired ? "expired" : `expires ${formatDate(invitation.expires_at)}`}</span>
						</span>
						<span className={classes.actions}>
							<Button onClick={() => resend.mutate(invitation.id)} pending={resend.isPending && resend.variables === invitation.id}>
								{invitation.expired ? "Renew" : "Resend"}
							</Button>
							<ConfirmDestructive
								targetName={invitation.email}
								verb="Revoke"
								consequences="The link in the invitation stops working."
								onConfirm={() => revoke.mutateAsync(invitation.id)}
								trigger={<Button intent="error">Revoke</Button>}
							/>
						</span>
					</li>
				))}
			</ul>
			<ActionError error={resend.error ?? revoke.error} />
		</section>
	);
}
