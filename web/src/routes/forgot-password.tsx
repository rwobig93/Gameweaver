import { createFileRoute } from "@tanstack/react-router";
import { AuthPage, ForgotPasswordForm } from "@/features/auth";

export const Route = createFileRoute("/forgot-password")({
	staticData: { crumb: "Forgot password" },
	component: ForgotPasswordPage,
});

function ForgotPasswordPage() {
	return (
		<AuthPage heading="Forgot your password?">
			<ForgotPasswordForm />
		</AuthPage>
	);
}
