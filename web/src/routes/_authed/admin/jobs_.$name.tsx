import { createFileRoute } from "@tanstack/react-router";
import { requireVerb } from "@/features/admin/guard";
import { JobPage } from "@/features/admin/jobs";
import { jobName } from "@/features/admin/labels";

export const Route = createFileRoute("/_authed/admin/jobs_/$name")({
	beforeLoad: ({ context }) => requireVerb(context.session, "jobs.manage"),
	staticData: { crumb: (match) => jobName((match.params as { name: string }).name) },
	component: AdminJob,
});

function AdminJob() {
	const { name } = Route.useParams();
	return <JobPage key={name} name={name} />;
}
