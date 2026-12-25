import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type SimpleColumn, SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Badge, Button, Card, ConfirmDestructive, EmptyState, ErrorState, Skeleton, Text, useToast } from "@/components/ui";
import { AddGrantForm } from "@/features/people";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { formatDate } from "@/lib/format/dateTime";
import { type HostGrant, hostsApi } from "./api";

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
		return (
			<Card>
				<Skeleton shape="block" />
			</Card>
		);
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}

	const columns: SimpleColumn<HostGrant>[] = [
		{
			id: "who",
			header: "Who",
			primary: true,
			cell: (grant) => (
				<>
					{grant.principal_type}{" "}
					<Text as="span" mono>
						{grant.principal_id}
					</Text>{" "}
					{grant.owner ? <Badge tone="primary">Owner</Badge> : null}
				</>
			),
		},
		{ id: "permission", header: "Permission", cell: (grant) => permissionText(grant.permission) },
		{ id: "since", header: "Since", cell: (grant) => formatDate(grant.created_at) },
	];
	if (canManage) {
		columns.push({
			id: "actions",
			header: "Actions",
			hideHeader: true,
			align: "end",
			cell: (grant) =>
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
		});
	}

	return (
		<Stack gap="lg">
			{query.data.length === 0 ? (
				<EmptyState title="No grants" description="Only administrators can use this host until a grant is added." />
			) : (
				<Section title="Grants" flush>
					<SimpleTable caption="Grants on this host" columns={columns} rows={query.data} rowKey={(grant) => grant.id} />
				</Section>
			)}
			{canManage ? (
				<Section title="New grant">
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
				</Section>
			) : null}
		</Stack>
	);
}
