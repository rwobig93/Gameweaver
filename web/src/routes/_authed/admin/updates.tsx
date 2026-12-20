import { createFileRoute } from "@tanstack/react-router";
import { requireVerb } from "@/features/admin/guard";
import { UpdatesPage } from "@/features/updates";
import { WovenAutoRolloutStatus } from "@/features/updates/WovenAutoRolloutStatus";
import { WovenBundleStatus } from "@/features/updates/WovenBundleStatus";

/** The server's update sections, then one mounted section per further feature, appended in order. */
function UpdatesRoute() {
	return (
		<UpdatesPage>
			<WovenBundleStatus />
			<WovenAutoRolloutStatus />
		</UpdatesPage>
	);
}

export const Route = createFileRoute("/_authed/admin/updates")({
	beforeLoad: ({ context }) => requireVerb(context.session, "system.update"),
	staticData: { crumb: "Updates" },
	component: UpdatesRoute,
});
