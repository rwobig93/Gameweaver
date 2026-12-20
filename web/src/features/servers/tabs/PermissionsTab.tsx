import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Badge, Button, ConfirmDestructive, EmptyState, ErrorState, Skeleton, useToast } from "@/components/ui";
import { AddGrantForm } from "@/features/people";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { type Grant, serversApi } from "../api";
import { useFailureToast } from "../notify";
import classes from "../Servers.module.css";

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
		<div className={classes.stack}>
			{query.data.length === 0 ? (
				<EmptyState title="No grants" description="Only administrators and the owner can use this server until a grant is added." />
			) : (
				<div className={classes.tableWrap}>
					<table className={classes.table}>
						<caption className="gw-sr-only">Grants on this server</caption>
						<thead>
							<tr>
								<th scope="col">Who</th>
								<th scope="col">Permission</th>
								<th scope="col">Since</th>
								{canManage ? (
									<th scope="col">
										<span className="gw-sr-only">Actions</span>
									</th>
								) : null}
							</tr>
						</thead>
						<tbody>
							{query.data.map((grant) => (
								<tr key={grant.id}>
									<th scope="row">
										{grant.principal_type} <code>{grant.principal_id}</code> {grant.owner ? <Badge tone="primary">Owner</Badge> : null}
									</th>
									<td>{levelOf(grant.permission)}</td>
									<td>{formatDate(grant.created_at)}</td>
									{canManage ? (
										<td>
											{grant.owner ? null : (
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
											)}
										</td>
									) : null}
								</tr>
							))}
						</tbody>
					</table>
				</div>
			)}
			{canManage ? <AddGrant serverId={serverId} /> : null}
		</div>
	);
}
