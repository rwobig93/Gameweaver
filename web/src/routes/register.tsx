import { createFileRoute } from "@tanstack/react-router";
import { AuthPage, RegisterForm } from "@/features/auth";

export const Route = createFileRoute("/register")({
	staticData: { crumb: "Create an account" },
	component: RegisterPage,
});

function RegisterPage() {
	return (
		<AuthPage heading="Create an account">
			<RegisterForm />
		</AuthPage>
	);
}
