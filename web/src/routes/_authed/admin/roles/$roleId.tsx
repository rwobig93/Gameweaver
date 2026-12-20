import { createFileRoute } from "@tanstack/react-router";
import { requireVerb } from "@/features/admin/guard";
import { RoleDetailPage } from "@/features/admin/roles";

export const Route = createFileRoute("/_authed/admin/roles/$roleId")({
	beforeLoad: ({ context }) => requireVerb(context.session, "role.manage"),
	staticData: { crumb: "Role" },
	component: AdminRole,
});

function AdminRole() {
	const { roleId } = Route.useParams();
	const { session } = Route.useRouteContext();
	return <RoleDetailPage roleId={roleId} canManage actorIsAdmin={session.permissions.admin} actorVerbs={session.permissions.verbs} />;
}
