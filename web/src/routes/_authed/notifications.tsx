import { createFileRoute } from "@tanstack/react-router";
import { PageHeader, PageLayout } from "@/components/layout";
import { NotificationCenter } from "@/features/notifications";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";

export const Route = createFileRoute("/_authed/notifications")({
	staticData: { crumb: "Notifications" },
	component: NotificationsPage,
});

function NotificationsPage() {
	const breadcrumbs = useBreadcrumbs();
	return (
		<PageLayout width="form">
			<PageHeader title="Notifications" breadcrumbs={breadcrumbs} />
			<NotificationCenter />
		</PageLayout>
	);
}
