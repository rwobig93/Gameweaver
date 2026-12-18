import { createRootRoute, Outlet } from "@tanstack/react-router";
import { NotFoundPage, SkipLink, useRouteFocus } from "@/features/shell";

function RootLayout() {
	useRouteFocus();
	return (
		<>
			<SkipLink />
			<Outlet />
		</>
	);
}

export const Route = createRootRoute({ component: RootLayout, notFoundComponent: NotFoundPage });
