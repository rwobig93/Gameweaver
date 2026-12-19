import { createFileRoute, type SearchSchemaInput } from "@tanstack/react-router";
import { ServersPage, serversSearchSchema } from "@/features/servers";

export const Route = createFileRoute("/_authed/servers/")({
	validateSearch: (search: Record<string, unknown> & SearchSchemaInput) => serversSearchSchema.parse(search),
	staticData: { crumb: "Servers" },
	component: ServersPage,
});
