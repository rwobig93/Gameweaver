import { createFileRoute, Outlet } from "@tanstack/react-router";
import { AdminNav } from "@/features/admin/AdminNav";

export const Route = createFileRoute("/_authed/admin")({
	staticData: { crumb: "Admin" },
	component: AdminLayout,
});

function AdminLayout() {
	const { session } = Route.useRouteContext();
	return (
		<>
			<AdminNav permissions={session.permissions} />
			<Outlet />
		</>
	);
}
