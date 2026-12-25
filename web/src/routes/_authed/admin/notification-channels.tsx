import { createFileRoute } from "@tanstack/react-router";
import { AdminPage } from "@/features/admin/AdminPage";
import { ChannelsPage } from "@/features/notifications";

export const Route = createFileRoute("/_authed/admin/notification-channels")({
	staticData: { crumb: "Notification channels" },
	component: AdminChannels,
});

function AdminChannels() {
	return (
		<AdminPage title="Notification channels" width="form">
			<ChannelsPage />
		</AdminPage>
	);
}
