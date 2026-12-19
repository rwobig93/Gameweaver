import { createFileRoute, type SearchSchemaInput, useNavigate } from "@tanstack/react-router";
import { ServerDetailPage, serverSearchSchema, viewerOf } from "@/features/servers";

export const Route = createFileRoute("/_authed/servers/$serverId")({
	validateSearch: (search: Record<string, unknown> & SearchSchemaInput) => serverSearchSchema.parse(search),
	staticData: { crumb: "Server" },
	component: ServerRoute,
});

function ServerRoute() {
	const { serverId } = Route.useParams();
	const { tab } = Route.useSearch();
	const { session } = Route.useRouteContext();
	const navigate = useNavigate();
	return (
		<ServerDetailPage
			serverId={serverId}
			tab={tab}
			viewer={viewerOf(session)}
			onTabChange={(next) => void navigate({ to: ".", search: { tab: next } })}
			onGone={() => void navigate({ to: "/servers" })}
		/>
	);
}
