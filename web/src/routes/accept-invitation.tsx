import { createFileRoute } from "@tanstack/react-router";
import { AcceptInvitationForm, AuthPage } from "@/features/auth";

// The invitation email links to /accept-invitation#token=...
export const Route = createFileRoute("/accept-invitation")({
	staticData: { crumb: "Accept invitation" },
	component: AcceptInvitationPage,
});

function AcceptInvitationPage() {
	return (
		<AuthPage heading="Accept your invitation">
			<AcceptInvitationForm />
		</AuthPage>
	);
}
