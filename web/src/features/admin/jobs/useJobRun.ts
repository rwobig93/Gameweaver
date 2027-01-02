import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import { queryKeys } from "@/lib/api/keys";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import { wsManager } from "@/lib/ws/manager";
import { useTopic } from "@/lib/ws/useTopic";
import { jobsApi, type RunView } from "./api";
import { JobLog } from "./jobLog";
import { applyRunEvent, newestRun } from "./runState";

/** How often a running run is read again while there is no live connection. */
export const OFFLINE_POLL_MS = 5000;

/**
 * One run and its log: read over REST, then followed on `job:{run_id}`. The topic is subscribed first, and everything is
 * read again once the server confirms it, so nothing that happens in between is missed. Mount it once per run id.
 */
export function useJobRun(runId: string) {
	const client = useQueryClient();
	const [log] = useState(() => new JobLog((after) => jobsApi.log(runId, after)));

	const query = useQuery({
		queryKey: queryKeys.admin.jobRun(runId),
		queryFn: async () => newestRun(client.getQueryData<RunView>(queryKeys.admin.jobRun(runId)), await jobsApi.getRun(runId)),
		retry: false,
		staleTime: 0,
		refetchInterval: (state) => (state.state.data?.outcome === "running" && wsManager.state.value.kind !== "live" ? OFFLINE_POLL_MS : false),
	});
	const { refetch } = query;

	const reload = useCallback(() => {
		void refetch();
		void log.sync();
	}, [refetch, log]);

	const onEvent = (payload: EventPayload): void => {
		if (payload.type === "job_log") {
			log.add(payload.lines);
		} else if (payload.type === "job_run" && payload.run.run_id === runId) {
			client.setQueryData<RunView>(queryKeys.admin.jobRun(runId), (run) => (run ? applyRunEvent(run, payload.run) : run));
			// The event does not say when the run ended
			if (payload.run.outcome !== "running") {
				void refetch();
			}
		}
	};
	const connection = useTopic(`job:${runId}`, onEvent, { onSubscribed: reload, onResync: reload, onDenied: reload });

	useEffect(() => {
		void log.sync();
	}, [log]);
	const lines = query.data?.log_lines;
	useEffect(() => {
		if (lines !== undefined) {
			log.expect(lines);
		}
	}, [log, lines]);

	const snapshot = useSyncExternalStore(log.state.subscribe, log.state.getSnapshot);
	return { query, log: snapshot, connection };
}
