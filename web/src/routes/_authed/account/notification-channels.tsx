import { createFileRoute } from "@tanstack/react-router";
import { AccountPage } from "@/features/account";
import { ChannelsPage } from "@/features/notifications";

export const Route = createFileRoute("/_authed/account/notification-channels")({
	staticData: { crumb: "My channels" },
	component: OwnChannelsPage,
});

function OwnChannelsPage() {
	return (
		<AccountPage title="Notification channels">
			<ChannelsPage scope="own" />
		</AccountPage>
	);
}
