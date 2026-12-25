import { createFileRoute } from "@tanstack/react-router";
import { PageHeader, PageLayout } from "@/components/layout";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { CreateWizard } from "@/features/wizard";

export const Route = createFileRoute("/_authed/servers/new")({
	staticData: { crumb: "New server" },
	component: NewServerPage,
});

function NewServerPage() {
	const { session } = Route.useRouteContext();
	const breadcrumbs = useBreadcrumbs();
	return (
		<PageLayout width="form">
			<PageHeader title="Create a server" breadcrumbs={breadcrumbs} />
			<CreateWizard userId={session.user.id} />
		</PageLayout>
	);
}
