import { createFileRoute } from "@tanstack/react-router";
import { AuthPage, VerifyEmail } from "@/features/auth";

export const Route = createFileRoute("/verify-email")({
	staticData: { crumb: "Confirm email" },
	component: VerifyEmailPage,
});

function VerifyEmailPage() {
	return (
		<AuthPage heading="Confirm your email address">
			<VerifyEmail />
		</AuthPage>
	);
}
