import { createMemoryHistory, createRootRoute, createRoute, createRouter, RouterProvider } from "@tanstack/react-router";
import { render, screen } from "@testing-library/react";
import { chunkReloadGuard, RouteErrorBoundary } from "./RouteErrorBoundary";

function renderFailing(error: Error) {
	const root = createRootRoute({ defaultErrorComponent: RouteErrorBoundary } as never);
	const broken = createRoute({
		getParentRoute: () => root,
		path: "/",
		component: () => {
			throw error;
		},
		errorComponent: RouteErrorBoundary,
	});
	const router = createRouter({ routeTree: root.addChildren([broken]), history: createMemoryHistory({ initialEntries: ["/"] }) });
	render(<RouterProvider router={router} />);
}

describe("RouteErrorBoundary", () => {
	afterEach(() => vi.restoreAllMocks());

	it("shows a retryable error for an ordinary failure", async () => {
		renderFailing(new Error("Boom"));
		expect(await screen.findByRole("alert")).toHaveTextContent("Boom");
		expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
	});

	it("reloads once for a chunk failure and shows the error when the guard is spent", async () => {
		const reload = vi.spyOn(chunkReloadGuard, "reload").mockImplementation(() => undefined);
		const canReload = vi.spyOn(chunkReloadGuard, "canReload").mockReturnValue(true);
		renderFailing(new TypeError("Failed to fetch dynamically imported module: /assets/a.js"));
		expect(await screen.findByText("Updating to the latest version")).toBeInTheDocument();
		expect(reload).toHaveBeenCalled();
		canReload.mockReturnValue(false);

		renderFailing(new TypeError("Failed to fetch dynamically imported module: /assets/a.js"));
		expect(await screen.findByRole("alert")).toHaveTextContent("could not be loaded");
	});
});
