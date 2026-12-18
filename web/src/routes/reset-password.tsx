import { createFileRoute } from "@tanstack/react-router";
import { AuthPage, ResetPasswordForm } from "@/features/auth";

export const Route = createFileRoute("/reset-password")({
	staticData: { crumb: "Reset password" },
	component: ResetPasswordPage,
});

function ResetPasswordPage() {
	return (
		<AuthPage heading="Choose a new password">
			<ResetPasswordForm />
		</AuthPage>
	);
}
