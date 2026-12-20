import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Badge, Button, ConfirmDestructive, EmptyState, ErrorState, Skeleton, useToast } from "@/components/ui";
import { AddGrantForm } from "@/features/people";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { type HostGrant, hostsApi } from "./api";
import classes from "./Hosts.module.css";

function permissionText(permission: string): string {
	return permission.startsWith("level:") ? `${permission.slice(6)} level` : permission;
}

/** The grants on a host; holders of the host permissions verb add and remove them. */
export function HostPermissions({ hostId, canManage = false }: { hostId: string; canManage?: boolean }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const query = useQuery({ queryKey: queryKeys.hosts.grants(hostId), queryFn: () => hostsApi.grants(hostId), retry: false });
	const changed = () => {
		void client.invalidateQueries({ queryKey: queryKeys.hosts.grants(hostId) });
		void client.invalidateQueries({ queryKey: queryKeys.hosts.permissions(hostId) });
	};
	const failed = (title: string, error: unknown) => {
		const described = describeError(error);
		toast({ title, description: described.message, tone: "error", ...(described.requestId ? { copyText: described.requestId } : {}) });
	};
	const remove = useMutation({
		mutationFn: (grant: HostGrant) => hostsApi.removeGrant(grant.id),
		onSuccess: changed,
		onError: (error) => {
			failed("Could not remove the grant", error);
			throw error;
		},
	});

	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	return (
		<div className={classes.stack}>
			{query.data.length === 0 ? (
				<EmptyState title="No grants" description="Only administrators can use this host until a grant is added." />
			) : (
				<table className={classes.table}>
					<caption className="gw-sr-only">Grants on this host</caption>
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
								<td>{permissionText(grant.permission)}</td>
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
			)}
			{canManage ? (
				<AddGrantForm
					label="Add a grant"
					onAdd={async (type, principal, permission) => {
						try {
							await hostsApi.addGrant(hostId, type, principal, permission);
						} catch (error) {
							failed("Could not add the grant", error);
							throw error;
						}
						toast({ title: "Grant added", tone: "success" });
						changed();
					}}
				/>
			) : null}
		</div>
	);
}
