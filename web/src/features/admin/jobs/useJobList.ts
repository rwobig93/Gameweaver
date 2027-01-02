import { useQuery, useQueryClient } from "@tanstack/react-query";
import { queryKeys } from "@/lib/api/keys";
import { useTopic } from "@/lib/ws/useTopic";
import { jobsApi } from "./api";

/** Polling interval while a run is in progress; stops as soon as nothing runs. */
export const RUNNING_POLL_MS = 2000;

/** The jobs with their last runs: refreshed when the `jobs` topic reports a run, and polled while one moves on. */
export function useJobList() {
	const client = useQueryClient();
	const refresh = () => void client.invalidateQueries({ queryKey: queryKeys.admin.jobs() });
	useTopic("jobs", refresh, { onSubscribed: refresh });
	return useQuery({
		queryKey: queryKeys.admin.jobs(),
		queryFn: () => jobsApi.list(),
		retry: false,
		staleTime: 0,
		refetchInterval: (state) => (state.state.data?.some((job) => job.running) ? RUNNING_POLL_MS : false),
	});
}
