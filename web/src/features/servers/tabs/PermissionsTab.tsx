import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Badge, Button, ConfirmDestructive, EmptyState, ErrorState, Skeleton, useToast } from "@/components/ui";
import { AddGrantForm } from "@/features/people";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { type Grant, serversApi } from "../api";
import { useFailureToast } from "../notify";

function AddGrant({ serverId }: { serverId: string }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	return (
		<AddGrantForm
			label="Add a grant"
			onAdd={async (type, principal, permission) => {
				try {
					await serversApi.addGrant(serverId, type, principal, permission);
				} catch (error) {
					fail("Could not add the grant", error);
					throw error;
				}
				toast({ title: "Grant added", tone: "success" });
				void client.invalidateQueries({ queryKey: queryKeys.servers.grants(serverId) });
				void client.invalidateQueries({ queryKey: queryKeys.servers.permissions(serverId) });
			}}
		/>
	);
}

function levelOf(permission: string): string {
	return permission.startsWith("level:") ? `${permission.slice(6)} level` : permission;
}

/** Grants on one server, by role and by user, each with its level; changing them needs the permissions verb. */
export function PermissionsTab({ serverId, canManage }: { serverId: string; canManage: boolean }) {
	const client = useQueryClient();
	const fail = useFailureToast();
	const query = useQuery({ queryKey: queryKeys.servers.grants(serverId), queryFn: () => serversApi.grants(serverId), retry: false });
	const remove = useMutation({
		mutationFn: (grant: Grant) => serversApi.removeGrant(grant.id),
		onSuccess: () => {
			void client.invalidateQueries({ queryKey: queryKeys.servers.grants(serverId) });
			void client.invalidateQueries({ queryKey: queryKeys.servers.permissions(serverId) });
		},
		onError: (error) => {
			fail("Could not remove the grant", error);
			throw error;
		},
	});
	if (query.isPending) {
		return (
			<div role="status" aria-label="Loading grants">
				<Skeleton shape="block" />
			</div>
		);
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	return (
		<Stack gap="lg">
			<Section title="Grants" flush>
				<SimpleTable
					caption="Grants on this server"
					rows={query.data}
					rowKey={(grant) => grant.id}
					empty={
						<EmptyState level={3} title="No grants" description="Only administrators and the owner can use this server until a grant is added." />
					}
					columns={[
						{
							id: "who",
							header: "Who",
							primary: true,
							cell: (grant) => (
								<>
									{grant.principal_type} <code>{grant.principal_id}</code> {grant.owner ? <Badge tone="primary">Owner</Badge> : null}
								</>
							),
						},
						{ id: "permission", header: "Permission", cell: (grant) => levelOf(grant.permission) },
						{ id: "since", header: "Since", cell: (grant) => formatDate(grant.created_at) },
						...(canManage
							? [
									{
										id: "actions",
										header: "Actions",
										hideHeader: true,
										align: "end" as const,
										cell: (grant: Grant) =>
											grant.owner ? null : (
												<ConfirmDestructive
													trigger={
														<Button intent="error" aria-label={`Remove grant of ${grant.principal_type} ${grant.principal_id}`}>
															Remove
														</Button>
													}
													targetName={`${grant.principal_type} ${grant.principal_id}`}
													verb="Remove"
													consequences="The grant is removed. Access that comes from other grants stays."
													onConfirm={() => remove.mutateAsync(grant)}
												/>
											),
									},
								]
							: []),
					]}
				/>
			</Section>
			{canManage ? (
				<Section title="Add a grant">
					<AddGrant serverId={serverId} />
				</Section>
			) : null}
		</Stack>
	);
}
