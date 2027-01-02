import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { queryKeys } from "@/lib/api/keys";
import { Throttle } from "@/lib/Throttle";
import { useTopic } from "@/lib/ws/useTopic";
import { jobsApi } from "./api";

/** Polling interval while a run is in progress; stops as soon as nothing runs. */
export const RUNNING_POLL_MS = 2000;
/** Least time between two reads caused by run events. */
export const REFRESH_THROTTLE_MS = 1000;

/** The jobs with their last runs: refreshed when the `jobs` topic reports a run, and polled while one moves on. */
export function useJobList() {
	const client = useQueryClient();
	const [refresh] = useState(() => new Throttle(() => void client.invalidateQueries({ queryKey: queryKeys.admin.jobs() }), REFRESH_THROTTLE_MS));
	useEffect(() => () => refresh.cancel(), [refresh]);
	// The topic also carries every command of every server, which says nothing about a job
	useTopic(
		"jobs",
		(payload) => {
			if (payload.type === "job_run") {
				refresh.run();
			}
		},
		{ onSubscribed: () => refresh.run() },
	);
	return useQuery({
		queryKey: queryKeys.admin.jobs(),
		queryFn: () => jobsApi.list(),
		retry: false,
		staleTime: 0,
		refetchInterval: (state) => (state.state.data?.some((job) => job.running) ? RUNNING_POLL_MS : false),
	});
}
