import { createFileRoute } from "@tanstack/react-router";
import { requireVerb } from "@/features/admin/guard";
import { UserDetailPage } from "@/features/admin/users";

export const Route = createFileRoute("/_authed/admin/users/$userId")({
	beforeLoad: ({ context }) => requireVerb(context.session, "user.manage"),
	staticData: { crumb: "Account" },
	component: AdminUser,
});

function AdminUser() {
	const { userId } = Route.useParams();
	const { session } = Route.useRouteContext();
	return <UserDetailPage userId={userId} selfId={session.user.id} actorIsAdmin={session.permissions.admin} smtpRequired={session.setup.smtp_required} />;
}
