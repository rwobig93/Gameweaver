import { Link } from "@tanstack/react-router";
import type { DataColumn } from "@/components/data";
import { Badge } from "@/components/ui";
import { formatDate } from "@/lib/format/dateTime";
import classes from "../Admin.module.css";
import type { UserSummary } from "./api";

export function statusOf(user: Pick<UserSummary, "disabled" | "pending">): "disabled" | "pending" | "active" {
	if (user.disabled) {
		return "disabled";
	}
	return user.pending ? "pending" : "active";
}

export const STATUS_LABEL = { active: "Active", disabled: "Disabled", pending: "Pending" } as const;

/** Columns of the accounts table; `roleNames` maps role ids to names. */
export function userColumns(roleNames: ReadonlyMap<string, string>): DataColumn<UserSummary>[] {
	return [
		{
			id: "name",
			header: "Name",
			sortField: "display_name",
			primary: true,
			cell: (user) => (
				<Link to="/admin/users/$userId" params={{ userId: user.id }}>
					{user.display_name}
					<span className={classes.key}>{user.username}</span>
				</Link>
			),
		},
		{
			id: "email",
			header: "Email",
			sortField: "email",
			cell: (user) =>
				user.email ? (
					<>
						{user.email} {user.email_verified ? null : <Badge tone="warning">Unconfirmed</Badge>}
					</>
				) : (
					"-"
				),
		},
		{ id: "kind", header: "Type", cell: (user) => (user.kind === "service" ? "Service account" : "Person") },
		{
			id: "roles",
			header: "Roles",
			cell: (user) => (user.roles.length === 0 ? "-" : user.roles.map((id) => roleNames.get(id) ?? "Unknown role").join(", ")),
		},
		{
			id: "status",
			header: "Status",
			cell: (user) => {
				const status = statusOf(user);
				return (
					<>
						<Badge tone={status === "active" ? "success" : "warning"}>{STATUS_LABEL[status]}</Badge>{" "}
						{user.mfa_enabled ? <Badge tone="info">MFA</Badge> : null}
					</>
				);
			},
		},
		{ id: "created", header: "Created", sortField: "created_at", cell: (user) => formatDate(user.created_at) },
	];
}
