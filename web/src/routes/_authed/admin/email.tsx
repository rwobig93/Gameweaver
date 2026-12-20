import { createFileRoute } from "@tanstack/react-router";
import { EmailPage } from "@/features/admin/settings";

export const Route = createFileRoute("/_authed/admin/email")({
	staticData: { crumb: "Email" },
	component: AdminEmail,
});

function AdminEmail() {
	const { session } = Route.useRouteContext();
	return <EmailPage defaultRecipient={session.user.email ?? ""} />;
}
