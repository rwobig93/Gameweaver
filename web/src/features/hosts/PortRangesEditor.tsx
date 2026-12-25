import { useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Badge, Button, ErrorState, Skeleton, Text, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type HostDetail, type HostServer, hostsApi } from "./api";
import { checkPortRanges, portInRanges } from "./format";

const PORT_KINDS = ["game", "query", "rcon", "peer"] as const;

function allocations(servers: readonly HostServer[]): Array<{ serverId: string; server: string; kind: string; port: number }> {
	return servers.flatMap((server) =>
		PORT_KINDS.flatMap((kind) => {
			const port = server.ports[kind];
			return port === null || port === undefined ? [] : [{ serverId: server.id, server: server.name, kind, port }];
		}),
	);
}

/** Edits the ranges the server may allocate from and lists the ports servers hold now. */
export function PortRangesEditor({ host, canEdit = true }: { host: HostDetail; canEdit?: boolean }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [text, setText] = useState(host.port_ranges);
	const [pending, setPending] = useState(false);
	const servers = useQuery({ queryKey: queryKeys.hosts.servers(host.id), queryFn: () => hostsApi.servers(host.id) });
	const checked = checkPortRanges(text);
	const dirty = checked.ok && checked.value !== host.port_ranges;

	const save = async (event: FormEvent) => {
		event.preventDefault();
		if (!checked.ok) {
			return;
		}
		setPending(true);
		try {
			const updated = await hostsApi.setPortRanges(host.id, checked.value);
			client.setQueryData(queryKeys.hosts.detail(host.id), updated);
			setText(updated.port_ranges);
			toast({ title: "Port ranges saved", tone: "success" });
		} catch (error) {
			const described = describeError(error);
			toast({
				title: "Could not save the port ranges",
				description: described.message,
				tone: "error",
				...(described.requestId ? { copyText: described.requestId } : {}),
			});
		} finally {
			setPending(false);
		}
	};

	const error = servers.isError ? describeError(servers.error) : null;
	const rows = servers.data ? allocations(servers.data) : [];

	return (
		<Stack gap="lg">
			<Section title="Allocation ranges">
				<form onSubmit={(event) => void save(event)} noValidate>
					<Stack>
						<TextField
							label="Port ranges"
							hint="Ports and ranges the server may allocate from, such as 27015-27050,7777-7800. Without ranges, new servers get no ports."
							value={text}
							error={checked.ok ? null : checked.message}
							onChange={(event) => setText(event.target.value)}
							readOnly={!canEdit}
							spellCheck={false}
							autoComplete="off"
						/>
						{canEdit ? (
							<Stack direction="row" gap="sm">
								<Button type="submit" intent="primary" variant="filled" pending={pending} disabled={!dirty}>
									Save
								</Button>
								<Button intent="neutral" disabled={text === host.port_ranges} onClick={() => setText(host.port_ranges)}>
									Reset
								</Button>
							</Stack>
						) : null}
					</Stack>
				</form>
			</Section>
			<Section title="Current allocations" flush={rows.length > 0}>
				{servers.isPending ? (
					<Skeleton shape="block" />
				) : error ? (
					<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void servers.refetch()} />
				) : rows.length === 0 ? (
					<Text tone="muted">No server holds a port on this host</Text>
				) : (
					<SimpleTable
						caption="Ports held by servers on this host"
						rows={rows}
						rowKey={(row) => `${row.serverId}-${row.kind}`}
						columns={[
							{ id: "server", header: "Server", primary: true, cell: (row) => row.server },
							{ id: "use", header: "Use", cell: (row) => row.kind },
							{ id: "port", header: "Port", align: "end", cell: (row) => row.port },
							{
								id: "range",
								header: "Range",
								cell: (row) =>
									portInRanges(host.port_ranges, row.port) ? (
										<Badge tone="success">Inside</Badge>
									) : (
										<Badge tone="warning">Outside the ranges</Badge>
									),
							},
						]}
					/>
				)}
			</Section>
		</Stack>
	);
}
