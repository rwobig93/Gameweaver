import { createFileRoute } from "@tanstack/react-router";
import { AccountPage, PreferencesForm } from "@/features/account";

export const Route = createFileRoute("/_authed/account/preferences")({
	staticData: { crumb: "Preferences" },
	component: PreferencesPage,
});

function PreferencesPage() {
	return (
		<AccountPage title="Preferences">
			<PreferencesForm />
		</AccountPage>
	);
}
