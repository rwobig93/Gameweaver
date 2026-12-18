import { createBrowserHistory, createMemoryHistory, createRouter, type RouterHistory } from "@tanstack/react-router";
import { NotFoundPage, RouteErrorBoundary } from "@/features/shell";
import { routeTree } from "@/routeTree.gen";

export function createAppRouter(history?: RouterHistory) {
	return createRouter({
		routeTree,
		history: history ?? createBrowserHistory(),
		defaultPreload: "intent",
		scrollRestoration: true,
		defaultErrorComponent: RouteErrorBoundary,
		defaultNotFoundComponent: NotFoundPage,
	});
}

export function createMemoryRouter(initialEntries: string[]) {
	return createAppRouter(createMemoryHistory({ initialEntries }));
}

declare module "@tanstack/react-router" {
	interface Register {
		router: ReturnType<typeof createAppRouter>;
	}
}
