import { createFileRoute } from "@tanstack/react-router";
import { AuthPage, SsoLanding } from "@/features/auth";
import { cleanReturnTo } from "@/features/shell";

interface SsoSearch {
	result?: "ok" | "error";
	reason?: string;
	flow?: string;
	return_to?: string;
}

export const Route = createFileRoute("/login_/sso")({
	// The query string is forgeable, so the return path is validated here and not trusted from the server's redirect
	validateSearch: (search: Record<string, unknown>): SsoSearch => ({
		...(search.result === "ok" || search.result === "error" ? { result: search.result } : {}),
		...(typeof search.reason === "string" ? { reason: search.reason.slice(0, 64) } : {}),
		...(typeof search.flow === "string" ? { flow: search.flow.slice(0, 16) } : {}),
		...(typeof search.return_to === "string" ? { return_to: cleanReturnTo(search.return_to) } : {}),
	}),
	staticData: { crumb: "Sign in" },
	component: SsoPage,
});

function SsoPage() {
	const search = Route.useSearch();
	return (
		<AuthPage heading="Sign in">
			<SsoLanding result={search.result} reason={search.reason} flow={search.flow} returnTo={cleanReturnTo(search.return_to)} />
		</AuthPage>
	);
}
