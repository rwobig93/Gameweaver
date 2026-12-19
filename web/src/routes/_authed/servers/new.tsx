import { createFileRoute } from "@tanstack/react-router";
import { CreateWizard } from "@/features/wizard";

export const Route = createFileRoute("/_authed/servers/new")({
	staticData: { crumb: "New server" },
	component: NewServerPage,
});

function NewServerPage() {
	const { session } = Route.useRouteContext();
	return (
		<>
			<h1>Create a server</h1>
			<CreateWizard userId={session.user.id} />
		</>
	);
}
