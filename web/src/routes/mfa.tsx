import { createFileRoute } from "@tanstack/react-router";
import { AuthPage, MfaChallenge } from "@/features/auth";
import { cleanReturnTo } from "@/features/shell";

interface MfaSearch {
	return_to?: string;
}

export const Route = createFileRoute("/mfa")({
	validateSearch: (search: Record<string, unknown>): MfaSearch =>
		typeof search.return_to === "string" ? { return_to: cleanReturnTo(search.return_to) } : {},
	staticData: { crumb: "Two-factor authentication" },
	component: MfaPage,
});

function MfaPage() {
	const search = Route.useSearch();
	return (
		<AuthPage heading="Two-factor authentication">
			<MfaChallenge returnTo={cleanReturnTo(search.return_to)} />
		</AuthPage>
	);
}
