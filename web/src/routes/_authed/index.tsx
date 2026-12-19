import { createFileRoute } from "@tanstack/react-router";
import { DashboardPage } from "@/features/dashboard";

export const Route = createFileRoute("/_authed/")({
	staticData: { crumb: "Dashboard" },
	component: DashboardPage,
});
