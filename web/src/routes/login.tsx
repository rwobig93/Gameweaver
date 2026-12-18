import { createFileRoute, redirect } from "@tanstack/react-router";
import { AuthPage, authApi, LoginForm } from "@/features/auth";
import { cleanReturnTo, sessionClient } from "@/features/shell";

interface LoginSearch {
	return_to?: string;
	local?: boolean;
}

export const Route = createFileRoute("/login")({
	validateSearch: (search: Record<string, unknown>): LoginSearch => ({
		...(typeof search.return_to === "string" ? { return_to: cleanReturnTo(search.return_to) } : {}),
		...(search.local === true || search.local === "1" || search.local === 1 ? { local: true } : {}),
	}),
	beforeLoad: async ({ search }) => {
		if (await sessionClient.load()) {
			throw redirect({ href: cleanReturnTo(search.return_to) });
		}
		// A failed status check must not lock people out of the form
		const setupRequired = await authApi.isSetupRequired().catch(() => false);
		if (setupRequired) {
			throw redirect({ to: "/setup" });
		}
	},
	staticData: { crumb: "Sign in" },
	component: LoginPage,
});

function LoginPage() {
	const search = Route.useSearch();
	return (
		<AuthPage heading="Sign in">
			<LoginForm returnTo={cleanReturnTo(search.return_to)} local={search.local === true} />
		</AuthPage>
	);
}
