import { createFileRoute } from "@tanstack/react-router";
import { AccountPage } from "@/features/account";
import { NotificationPreferences } from "@/features/notifications";

export const Route = createFileRoute("/_authed/account/notifications")({
	staticData: { crumb: "Notifications" },
	component: NotificationPreferencesPage,
});

function NotificationPreferencesPage() {
	return (
		<AccountPage title="Notifications">
			<NotificationPreferences />
		</AccountPage>
	);
}
