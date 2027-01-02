import { useMutation, useQuery } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { Button, useToast } from "@/components/ui";
import { jobsApi } from "@/features/admin/jobs/api";
import { useCan } from "@/features/shell/useCan";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { gamesApi } from "./api";

const SYNC_JOB = "steam.sync";

/** Starts the Steam sync and leads to its run, and links to the newest run. Only for those who may manage games. */
export function SteamSyncActions() {
	const { toast } = useToast();
	const navigate = useNavigate();
	const allowed = useCan()("game.manage");
	const newest = useQuery({
		queryKey: queryKeys.admin.jobRuns(SYNC_JOB, 1),
		queryFn: async () => (await jobsApi.runs(SYNC_JOB, 1, 1)).items[0] ?? null,
		enabled: allowed,
		retry: false,
		staleTime: 0,
	});
	const sync = useMutation({
		mutationFn: () => gamesApi.syncSteam(),
		onSuccess: (runId) => {
			toast({ title: "Steam sync started", description: "The first run can take half an hour", tone: "info" });
			void navigate({ to: "/admin/jobs/runs/$runId", params: { runId } });
		},
		onError: (error) => {
			const described = describeError(error);
			toast({
				title: "Could not start the Steam sync",
				description: described.message,
				tone: "error",
				...(described.requestId ? { copyText: described.requestId } : {}),
			});
			void newest.refetch();
		},
	});

	if (!allowed) {
		return null;
	}
	return (
		<>
			{newest.data ? (
				<Button asChild intent="neutral" variant="text">
					<Link to="/admin/jobs/runs/$runId" params={{ runId: newest.data.id }}>
						{newest.data.outcome === "running" ? "Sync progress" : "Last sync run"}
					</Link>
				</Button>
			) : null}
			<Button intent="neutral" pending={sync.isPending} onClick={() => sync.mutate()}>
				Sync Steam catalog
			</Button>
		</>
	);
}
