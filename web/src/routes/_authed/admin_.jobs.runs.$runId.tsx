import { createFileRoute } from "@tanstack/react-router";
import { requireAnyVerb } from "@/features/admin/guard";
import { JobRunPage } from "@/features/admin/jobs";

// Outside the admin layout: holders of `game.manage` open runs of catalog jobs and have no Admin page to go back to
export const Route = createFileRoute("/_authed/admin_/jobs/runs/$runId")({
	beforeLoad: ({ context }) => requireAnyVerb(context.session, ["jobs.manage", "game.manage"]),
	staticData: { crumb: "Job run" },
	component: AdminJobRun,
});

function AdminJobRun() {
	const { runId } = Route.useParams();
	return <JobRunPage key={runId} runId={runId} />;
}
