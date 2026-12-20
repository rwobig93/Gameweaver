import { createFileRoute } from "@tanstack/react-router";
import { ChannelsPage } from "@/features/notifications";

export const Route = createFileRoute("/_authed/admin/notification-channels")({
	staticData: { crumb: "Notification channels" },
	component: ChannelsPage,
});
