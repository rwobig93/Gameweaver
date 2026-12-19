import { useQuery } from "@tanstack/react-query";
import { Badge, EmptyState, ErrorState, Skeleton } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { hostsApi } from "./api";
import classes from "./Hosts.module.css";

/** The grants on a host. Changing them is done on the permissions pages. */
export function HostPermissions({ hostId }: { hostId: string }) {
	const query = useQuery({ queryKey: queryKeys.hosts.grants(hostId), queryFn: () => hostsApi.grants(hostId), retry: false });
	if (query.isPending) {
		return <Skeleton shape="block" />;
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	if (query.data.length === 0) {
		return <EmptyState title="No grants" description="Only administrators can use this host until a grant is added." />;
	}
	return (
		<table className={classes.table}>
			<caption className="gw-sr-only">Grants on this host</caption>
			<thead>
				<tr>
					<th scope="col">Who</th>
					<th scope="col">Permission</th>
					<th scope="col">Since</th>
				</tr>
			</thead>
			<tbody>
				{query.data.map((grant) => (
					<tr key={grant.id}>
						<th scope="row">
							{grant.principal_type} <code>{grant.principal_id}</code> {grant.owner ? <Badge tone="primary">Owner</Badge> : null}
						</th>
						<td>{grant.permission}</td>
						<td>{new Date(grant.created_at).toLocaleDateString()}</td>
					</tr>
				))}
			</tbody>
		</table>
	);
}
