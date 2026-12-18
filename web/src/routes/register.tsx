import { createFileRoute } from "@tanstack/react-router";
import { AuthPage, authApi, RegisterForm } from "@/features/auth";

export const Route = createFileRoute("/register")({
	// A failed lookup leaves the form in place; the server still answers 404 while registration is closed
	loader: () =>
		authApi.providers().then(
			(list) => list.registration_enabled,
			() => true,
		),
	staticData: { crumb: "Create an account" },
	component: RegisterPage,
});

function RegisterPage() {
	const open = Route.useLoaderData();
	return (
		<AuthPage heading="Create an account">
			<RegisterForm closed={!open} />
		</AuthPage>
	);
}
