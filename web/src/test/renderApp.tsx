import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, createRootRoute, createRouter, RouterProvider } from "@tanstack/react-router";
import { render } from "@testing-library/react";
import type { ReactNode } from "react";
import { Toaster } from "@/components/ui";
import type { Session } from "@/features/shell/session";

/** Renders `ui` with the query client, toasts and a router, as the pages get them in the app; `session` signs somebody in. */
export async function renderWithApp(ui: ReactNode, path = "/", session?: Session) {
	const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	const router = createRouter({
		routeTree: createRootRoute({ beforeLoad: () => (session ? { session } : {}), component: () => ui }),
		history: createMemoryHistory({ initialEntries: [path] }),
	});
	const result = render(
		<QueryClientProvider client={client}>
			<Toaster>
				<RouterProvider router={router} />
			</Toaster>
		</QueryClientProvider>,
	);
	await router.load();
	return { ...result, client, router };
}
