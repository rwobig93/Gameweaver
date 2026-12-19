import { createFileRoute, type SearchSchemaInput } from "@tanstack/react-router";
import { ProfileList, profilesSearchSchema } from "@/features/profiles";

export const Route = createFileRoute("/_authed/profiles/")({
	validateSearch: (search: Record<string, unknown> & SearchSchemaInput) => profilesSearchSchema.parse(search),
	staticData: { crumb: "Profiles" },
	component: ProfileList,
});
