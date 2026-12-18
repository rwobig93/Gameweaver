import { createFileRoute } from "@tanstack/react-router";

export const Route = createFileRoute("/_authed/")({
	staticData: { crumb: "Dashboard" },
	component: DashboardPlaceholder,
});

function DashboardPlaceholder() {
	return <h1>Dashboard</h1>;
}
