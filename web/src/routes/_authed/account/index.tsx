import { createFileRoute } from "@tanstack/react-router";
import { AccountPage, ProfileForm } from "@/features/account";

export const Route = createFileRoute("/_authed/account/")({
	staticData: { crumb: "Account" },
	component: ProfilePage,
});

function ProfilePage() {
	const { session } = Route.useRouteContext();
	return (
		<AccountPage title="Account">
			<ProfileForm user={session.user} />
		</AccountPage>
	);
}
