import { createFileRoute } from "@tanstack/react-router";
import { requireVerb } from "@/features/admin/guard";
import { RolesPage } from "@/features/admin/roles";

export const Route = createFileRoute("/_authed/admin/roles/")({
	beforeLoad: ({ context }) => requireVerb(context.session, "role.manage"),
	staticData: { crumb: "Roles" },
	component: AdminRoles,
});

function AdminRoles() {
	return <RolesPage canManage />;
}
