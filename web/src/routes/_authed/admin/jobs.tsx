import { createFileRoute } from "@tanstack/react-router";
import { requireVerb } from "@/features/admin/guard";
import { JobsPage } from "@/features/admin/jobs";

export const Route = createFileRoute("/_authed/admin/jobs")({
	beforeLoad: ({ context }) => requireVerb(context.session, "jobs.manage"),
	staticData: { crumb: "Jobs" },
	component: JobsPage,
});
