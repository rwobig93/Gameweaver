import { createFileRoute, type SearchSchemaInput } from "@tanstack/react-router";
import { HostsPage, hostsSearchSchema } from "@/features/hosts";

export const Route = createFileRoute("/_authed/hosts/")({
	validateSearch: (search: Record<string, unknown> & SearchSchemaInput) => hostsSearchSchema.parse(search),
	staticData: { crumb: "Hosts" },
	component: HostsPage,
});
