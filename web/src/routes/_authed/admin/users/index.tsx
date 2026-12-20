import { createFileRoute, type SearchSchemaInput } from "@tanstack/react-router";
import { requireVerb } from "@/features/admin/guard";
import { UsersPage, usersSearchSchema } from "@/features/admin/users";

export const Route = createFileRoute("/_authed/admin/users/")({
	beforeLoad: ({ context }) => requireVerb(context.session, "user.manage"),
	validateSearch: (search: Record<string, unknown> & SearchSchemaInput) => usersSearchSchema.parse(search),
	staticData: { crumb: "Users" },
	component: AdminUsers,
});

function AdminUsers() {
	const { session } = Route.useRouteContext();
	return <UsersPage smtpRequired={session.setup.smtp_required} actorIsAdmin={session.permissions.admin} />;
}
