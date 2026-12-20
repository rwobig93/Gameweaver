import { type DataColumn, DataTable, type DataTableProps } from "@/components/data";
import { StatusBadge } from "@/components/status";
import { formatDateTime } from "@/lib/format/dateTime";
import type { HostSummary } from "./api";
import { HostLink, HostLoadCell, UpdateBadge } from "./HostBits";

export function hostColumns(serverCounts: ReadonlyMap<string, number> | undefined): DataColumn<HostSummary>[] {
	return [
		{ id: "status", header: "Status", sortField: "status", cell: (host) => <StatusBadge state={host.status} /> },
		{ id: "name", header: "Name", sortField: "name", primary: true, cell: (host) => <HostLink host={host} /> },
		{ id: "os", header: "System", cell: (host) => `${host.os} ${host.arch}` },
		{
			id: "version",
			header: "Woven",
			sortField: "woven_version",
			cell: (host) => (
				<>
					{host.woven_version || "unknown"} <UpdateBadge host={host} />
				</>
			),
		},
		{
			id: "seen",
			header: "Last seen",
			sortField: "last_seen_at",
			cell: (host) => (host.last_seen_at ? formatDateTime(host.last_seen_at) : "Never"),
		},
		{ id: "servers", header: "Servers", align: "end", cell: (host) => serverCounts?.get(host.id) ?? (serverCounts ? 0 : "-") },
		{ id: "load", header: "CPU and RAM", cell: (host) => <HostLoadCell host={host} /> },
	];
}

export type HostTableProps = Omit<DataTableProps<HostSummary>, "label" | "columns" | "rowKey"> & {
	serverCounts: ReadonlyMap<string, number> | undefined;
};

/** The hosts list as a sortable table. */
export function HostTable({ serverCounts, ...rest }: HostTableProps) {
	return <DataTable label="Hosts" columns={hostColumns(serverCounts)} rowKey={(host) => host.id} {...rest} />;
}
