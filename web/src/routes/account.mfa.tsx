import { createFileRoute, redirect } from "@tanstack/react-router";
import { AuthPage, MfaEnroll } from "@/features/auth";
import { cleanReturnTo, sessionClient } from "@/features/shell";

interface EnrollSearch {
	return_to?: string;
}

// Lives outside the app shell on purpose: while enrollment is required the rest of the API refuses the session, and the shell would fill with errors
export const Route = createFileRoute("/account/mfa")({
	validateSearch: (search: Record<string, unknown>): EnrollSearch =>
		typeof search.return_to === "string" ? { return_to: cleanReturnTo(search.return_to) } : {},
	beforeLoad: async ({ search }) => {
		if (!(await sessionClient.load())) {
			throw redirect({ to: "/login", search: { return_to: `/account/mfa?return_to=${encodeURIComponent(cleanReturnTo(search.return_to))}` } });
		}
	},
	staticData: { crumb: "Set up two-factor authentication" },
	component: EnrollPage,
});

function EnrollPage() {
	const search = Route.useSearch();
	return (
		<AuthPage heading="Set up two-factor authentication">
			<MfaEnroll returnTo={cleanReturnTo(search.return_to)} />
		</AuthPage>
	);
}
