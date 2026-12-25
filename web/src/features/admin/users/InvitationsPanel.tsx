import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Button, ConfirmDestructive, ErrorState, Skeleton, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { ActionError } from "../ActionError";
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
		<Section title="Pending invitations" flush>
			<SimpleTable
				caption="Pending invitations"
				columns={[
					{ id: "email", header: "Email", primary: true, cell: (invitation) => invitation.email },
					{
						id: "expires",
						header: "Expiry",
						cell: (invitation) => (invitation.expired ? "expired" : `expires ${formatDate(invitation.expires_at)}`),
					},
					{
						id: "actions",
						header: "Actions",
						hideHeader: true,
						align: "end",
						cell: (invitation) => (
							<Stack direction="row" gap="sm">
								<Button
									intent="neutral"
									onClick={() => resend.mutate(invitation.id)}
									pending={resend.isPending && resend.variables === invitation.id}
								>
									{invitation.expired ? "Renew" : "Resend"}
								</Button>
								<ConfirmDestructive
									targetName={invitation.email}
									verb="Revoke"
									consequences="The link in the invitation stops working."
									onConfirm={() => revoke.mutateAsync(invitation.id)}
									trigger={<Button intent="error">Revoke</Button>}
								/>
							</Stack>
						),
					},
				]}
				rows={query.data}
				rowKey={(invitation) => invitation.id}
			/>
			<ActionError error={resend.error ?? revoke.error} />
		</Section>
	);
}
