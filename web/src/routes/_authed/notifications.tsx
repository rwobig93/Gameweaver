import { createFileRoute } from "@tanstack/react-router";
import { NotificationCenter } from "@/features/notifications";

export const Route = createFileRoute("/_authed/notifications")({
	staticData: { crumb: "Notifications" },
	component: NotificationsPage,
});

function NotificationsPage() {
	return (
		<>
			<h1>Notifications</h1>
			<NotificationCenter />
		</>
	);
}
