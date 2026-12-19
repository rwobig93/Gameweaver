import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { HostDetailPage } from "@/features/hosts";

export const Route = createFileRoute("/_authed/hosts/$hostId")({
	staticData: { crumb: "Host" },
	component: HostRoute,
});

function HostRoute() {
	const { hostId } = Route.useParams();
	const navigate = useNavigate();
	return <HostDetailPage hostId={hostId} onDeleted={() => void navigate({ to: "/hosts" })} />;
}
