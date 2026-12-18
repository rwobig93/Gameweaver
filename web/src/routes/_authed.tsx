import { createFileRoute, redirect } from "@tanstack/react-router";
import { AppShell, cleanReturnTo, sessionClient } from "@/features/shell";

export const Route = createFileRoute("/_authed")({
	beforeLoad: async ({ location }) => {
		const session = await sessionClient.load();
		if (!session) {
			throw redirect({ to: "/login", search: { return_to: cleanReturnTo(location.href) } });
		}
		return { session };
	},
	component: AuthedLayout,
});

function AuthedLayout() {
	const { session } = Route.useRouteContext();
	return <AppShell session={session} />;
}
