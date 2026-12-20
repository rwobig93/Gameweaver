import { useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { Badge, Button, ErrorState, SectionHeader, Skeleton, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type HostDetail, type HostServer, hostsApi } from "./api";
import { checkPortRanges, portInRanges } from "./format";
import classes from "./Hosts.module.css";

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
		<div className={classes.stack}>
			<form className={classes.stack} onSubmit={(event) => void save(event)} noValidate>
				<TextField
					label="Port ranges"
					hint="Ports and ranges the server may allocate from, such as 27015-27050,7777-7800. Empty allows any free port."
					value={text}
					error={checked.ok ? null : checked.message}
					onChange={(event) => setText(event.target.value)}
					readOnly={!canEdit}
					spellCheck={false}
					autoComplete="off"
				/>
				<div className={classes.row} hidden={!canEdit}>
					<Button type="submit" intent="primary" variant="filled" pending={pending} disabled={!dirty}>
						Save
					</Button>
					<Button intent="secondary" disabled={text === host.port_ranges} onClick={() => setText(host.port_ranges)}>
						Reset
					</Button>
				</div>
			</form>
			<SectionHeader title="Current allocations" />
			{servers.isPending ? (
				<Skeleton shape="block" />
			) : error ? (
				<ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void servers.refetch()} />
			) : rows.length === 0 ? (
				<p className={classes.muted}>No server holds a port on this host</p>
			) : (
				<table className={classes.table}>
					<caption className="gw-sr-only">Ports held by servers on this host</caption>
					<thead>
						<tr>
							<th scope="col">Server</th>
							<th scope="col">Use</th>
							<th scope="col">Port</th>
							<th scope="col">Range</th>
						</tr>
					</thead>
					<tbody>
						{rows.map((row) => (
							<tr key={`${row.serverId}-${row.kind}`}>
								<th scope="row">{row.server}</th>
								<td>{row.kind}</td>
								<td>{row.port}</td>
								<td>
									{portInRanges(host.port_ranges, row.port) ? (
										<Badge tone="success">Inside</Badge>
									) : (
										<Badge tone="warning">Outside the ranges</Badge>
									)}
								</td>
							</tr>
						))}
					</tbody>
				</table>
			)}
		</div>
	);
}
