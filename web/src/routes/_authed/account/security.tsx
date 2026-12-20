import { createFileRoute } from "@tanstack/react-router";
import { AccountPage, LinkedIdentities, MfaPanel, PasswordForm, SessionsList, TokensPanel } from "@/features/account";

export const Route = createFileRoute("/_authed/account/security")({
	staticData: { crumb: "Security" },
	component: SecurityPage,
});

function SecurityPage() {
	const { session } = Route.useRouteContext();
	return (
		<AccountPage title="Security">
			<PasswordForm />
			<MfaPanel />
			<SessionsList />
			<TokensPanel verbs={session.permissions.verbs} />
			<LinkedIdentities />
		</AccountPage>
	);
}
