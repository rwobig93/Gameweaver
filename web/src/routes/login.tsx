import { createFileRoute, Link, redirect } from "@tanstack/react-router";
import { AddressHint, AuthPage, authApi, LoginForm, ProviderButtons } from "@/features/auth";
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
	// A failed provider lookup must not lock people out of the form
	loader: () => authApi.providers().catch(() => ({ providers: [], sso_only: false, registration_enabled: false })),
	staticData: { crumb: "Sign in" },
	component: LoginPage,
});

function LoginPage() {
	const search = Route.useSearch();
	const { providers, sso_only: ssoOnly, registration_enabled: canRegister } = Route.useLoaderData();
	const returnTo = cleanReturnTo(search.return_to);
	// With no provider to use, hiding the form would leave nobody able to sign in
	const showLocal = !ssoOnly || search.local === true || providers.length === 0;
	return (
		<AuthPage heading="Sign in">
			<AddressHint />
			<ProviderButtons providers={providers} returnTo={returnTo} />
			{showLocal ? (
				<>
					<LoginForm returnTo={returnTo} local={search.local === true} />
					<p>
						<Link to="/forgot-password">Forgot your password?</Link>
					</p>
				</>
			) : null}
			{canRegister ? (
				<p>
					<Link to="/register">Create an account</Link>
				</p>
			) : null}
		</AuthPage>
	);
}
