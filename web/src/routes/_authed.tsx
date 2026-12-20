import { createFileRoute, redirect } from "@tanstack/react-router";
import { AccountPreferencesSync } from "@/features/account/AccountPreferencesSync";
import { AppShell, cleanReturnTo, MFA_CHALLENGE_PATH, MFA_ENROLL_PATH, sessionClient } from "@/features/shell";
import { ApiError, ErrorCodes } from "@/lib/api/errors";

export const Route = createFileRoute("/_authed")({
	beforeLoad: async ({ location }) => {
		const returnTo = cleanReturnTo(location.href);
		const session = await sessionClient.load().catch((error: unknown) => {
			if (error instanceof ApiError && error.code === ErrorCodes.mfaRequired) {
				throw redirect({ href: `${MFA_CHALLENGE_PATH}?return_to=${encodeURIComponent(returnTo)}` });
			}
			throw error;
		});
		if (!session) {
			throw redirect({ to: "/login", search: { return_to: returnTo } });
		}
		if (session.session.mfa_enrollment_required) {
			throw redirect({ href: `${MFA_ENROLL_PATH}?return_to=${encodeURIComponent(returnTo)}` });
		}
		return { session };
	},
	component: AuthedLayout,
});

function AuthedLayout() {
	const { session } = Route.useRouteContext();
	return (
		<>
			<AccountPreferencesSync />
			<AppShell session={session} />
		</>
	);
}
