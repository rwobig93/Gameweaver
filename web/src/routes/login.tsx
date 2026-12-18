import { createFileRoute } from "@tanstack/react-router";
import { cleanReturnTo, Main } from "@/features/shell";

export const Route = createFileRoute("/login")({
	validateSearch: (search: Record<string, unknown>): { return_to?: string } =>
		typeof search.return_to === "string" ? { return_to: cleanReturnTo(search.return_to) } : {},
	staticData: { crumb: "Sign in" },
	component: LoginPlaceholder,
});

function LoginPlaceholder() {
	return (
		<Main>
			<h1>Sign in</h1>
		</Main>
	);
}
