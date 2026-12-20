import { createFileRoute } from "@tanstack/react-router";
import { ProvidersPage } from "@/features/admin/settings";

export const Route = createFileRoute("/_authed/admin/auth-providers")({
	staticData: { crumb: "Sign-in providers" },
	component: ProvidersPage,
});
