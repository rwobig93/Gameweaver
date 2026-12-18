import { createRootRoute, Outlet } from "@tanstack/react-router";
import { ReauthModal } from "@/features/auth";
import { ApiBindings, MfaStepUpDialog, NewVersionBanner, NotFoundPage, SkipLink, useRouteFocus } from "@/features/shell";

function RootLayout() {
	useRouteFocus();
	return (
		<>
			<SkipLink />
			<ApiBindings />
			<NewVersionBanner />
			<MfaStepUpDialog />
			<ReauthModal />
			<Outlet />
		</>
	);
}

export const Route = createRootRoute({ component: RootLayout, notFoundComponent: NotFoundPage });
