import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { z } from "zod";
import { DataTable, type FilterGroup, ListToolbar, listQueryKey, listSearchSchema, Pagination, useListSearch } from "@/components/data";
import { Alert, Button, EmptyState } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { AdminPage } from "../AdminPage";
import { usersApi } from "./api";
import { userColumns } from "./columns";
import { InvitationsPanel } from "./InvitationsPanel";
import { InviteDialog } from "./InviteDialog";
import { ServiceAccountDialog } from "./ServiceAccountDialog";

export const usersSearchSchema = listSearchSchema({
	sorts: ["username", "display_name", "email", "created_at"],
	defaultSort: "username",
	filters: {
		status: z.enum(["active", "disabled", "pending"]),
		kind: z.enum(["user", "service"]),
		role: z.string().max(64),
	},
});

export interface UsersPageProps {
	smtpRequired: boolean;
	actorIsAdmin: boolean;
}

function filterGroups(search: Record<string, unknown>, roles: { id: string; name: string }[]): FilterGroup[] {
	const value = (key: string): string | undefined => (typeof search[key] === "string" ? (search[key] as string) : undefined);
	return [
		{
			key: "status",
			label: "Status",
			value: value("status"),
			options: [
				{ value: "active", label: "Active" },
				{ value: "disabled", label: "Disabled" },
				{ value: "pending", label: "Pending" },
			],
		},
		{
			key: "kind",
			label: "Type",
			value: value("kind"),
			options: [
				{ value: "user", label: "People" },
				{ value: "service", label: "Service accounts" },
			],
		},
		{ key: "role", label: "Role", value: value("role"), options: roles.map((role) => ({ value: role.id, label: role.name })) },
	];
}

/** Accounts with search and status, type and role filters, plus invitations and service accounts. */
export function UsersPage({ smtpRequired, actorIsAdmin }: UsersPageProps) {
	const controls = useListSearch(usersSearchSchema);
	const { search } = controls;
	const roles = useQuery({ queryKey: queryKeys.admin.roles(), queryFn: () => usersApi.roles(), retry: false });
	const query = useQuery({
		queryKey: listQueryKey(queryKeys.admin.users(), search),
		queryFn: () => usersApi.list(search),
		placeholderData: keepPreviousData,
	});
	const roleNames = new Map((roles.data ?? []).map((role) => [role.id, role.name]));
	const error = query.isError ? describeError(query.error) : null;

	return (
		<AdminPage
			title="Users"
			actions={
				<>
					<ServiceAccountDialog />
					<InviteDialog smtpRequired={smtpRequired} actorIsAdmin={actorIsAdmin} />
				</>
			}
		>
			{smtpRequired ? (
				<Alert
					role="note"
					action={
						<Button asChild intent="neutral">
							<Link to="/admin/email">Set up email</Link>
						</Button>
					}
				>
					Invitations need verified email.
				</Alert>
			) : null}
			<ListToolbar
				searchLabel="Search users"
				text={controls.text}
				onTextChange={controls.setText}
				filters={filterGroups(search, roles.data ?? [])}
				onFilterChange={controls.setFilter}
			/>
			<DataTable
				label="Users"
				columns={userColumns(roleNames)}
				rows={query.data?.items}
				rowKey={(user) => user.id}
				loading={query.isPending}
				fetching={query.isFetching}
				error={error}
				onRetry={() => void query.refetch()}
				sort={{ field: search.sort, dir: search.dir }}
				onSort={controls.toggleSort}
				filtered={controls.filtered}
				onClearFilters={controls.clearFilters}
				empty={<EmptyState title="No users" description="Invite someone to create the first account." />}
				viewKey={JSON.stringify(search)}
			/>
			<Pagination page={search.page} perPage={search.per_page} total={query.data?.total ?? 0} onPageChange={controls.setPage} />
			<InvitationsPanel />
		</AdminPage>
	);
}
