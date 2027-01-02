import { createFileRoute, type SearchSchemaInput } from "@tanstack/react-router";
import { ActivityPage, activitySearchSchema } from "@/features/activity";

export const Route = createFileRoute("/_authed/activity")({
	validateSearch: (search: Record<string, unknown> & SearchSchemaInput) => activitySearchSchema.parse(search),
	staticData: { crumb: "Activity" },
	component: ActivityPage,
});
