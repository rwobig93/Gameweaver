import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { MdFileDownload, MdRefresh } from "react-icons/md";
import { Button, Card, EmptyState, ErrorState, Select, Skeleton } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { consoleApi, MAX_TAIL, toStream } from "./api";
import type { ConsoleItem } from "./buffer";
import classes from "./Console.module.css";
import { LogList } from "./LogList";

export interface LogViewerProps {
	serverId: string;
	serverName?: string;
}

function describe(error: unknown): { message: string; requestId?: string } {
	if (error instanceof ApiError) {
		return { message: error.message, requestId: error.requestId };
	}
	return { message: error instanceof Error ? error.message : "Could not load the log" };
}

/** Log files of a server: pick one, read its last lines and download it whole. */
export function LogViewer({ serverId, serverName }: LogViewerProps) {
	const [choice, setChoice] = useState<string | null>(null);
	const list = useQuery({ queryKey: queryKeys.serverConsole.logs(serverId), queryFn: () => consoleApi.logs(serverId) });
	const logs = list.data?.logs ?? [];
	const key = logs.find((log) => log.key === choice)?.key ?? logs[0]?.key ?? null;
	const tail = useQuery({
		queryKey: queryKeys.serverConsole.tail(serverId, key ?? "", MAX_TAIL),
		queryFn: () => consoleApi.tail(serverId, key ?? "", MAX_TAIL),
		enabled: key !== null,
	});

	if (list.isError) {
		return <ErrorState {...describe(list.error)} onRetry={() => void list.refetch()} retryPending={list.isFetching} />;
	}
	if (list.isPending) {
		return <Skeleton shape="block" />;
	}
	if (key === null) {
		return <EmptyState title="No logs" description="This server has no log files yet." />;
	}

	const items: ConsoleItem[] = (tail.data?.lines ?? []).map((line, index) => ({
		kind: "line",
		id: `t${index}`,
		seq: index + 1,
		at: line.at,
		stream: toStream(line.stream),
		text: line.text,
	}));
	const name = logs.find((log) => log.key === key)?.name ?? "log";
	const label = `${serverName ? `${serverName} ` : ""}${name}`;

	return (
		<Card className={classes.console}>
			<div className={classes.logPicker}>
				<Select label="Log" showLabel options={logs.map((log) => ({ value: log.key, label: log.name }))} value={key} onValueChange={setChoice} />
				<Button intent="neutral" startIcon={<MdRefresh aria-hidden="true" />} pending={tail.isFetching} onClick={() => void tail.refetch()}>
					Refresh
				</Button>
				{list.data && !list.data.host_online ? <span className={classes.reason}>The host is offline, so logs cannot be read right now</span> : null}
			</div>
			{tail.isError ? (
				<ErrorState {...describe(tail.error)} onRetry={() => void tail.refetch()} retryPending={tail.isFetching} />
			) : (
				<LogList
					key={key}
					items={items}
					label={`${label} (last ${MAX_TAIL} lines)`}
					fileName={`log-${serverId}`}
					emptyText={tail.isPending ? "Loading" : "This log is empty"}
					actions={
						<Button
							intent="neutral"
							startIcon={<MdFileDownload aria-hidden="true" />}
							onClick={() => window.location.assign(consoleApi.downloadUrl(serverId, key))}
						>
							Download full log
						</Button>
					}
				/>
			)}
		</Card>
	);
}
