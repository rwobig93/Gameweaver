import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import { render, screen } from "@testing-library/react";
import { Breadcrumbs, useBreadcrumbs } from "./Breadcrumbs";

function Headed() {
	return <header>{useBreadcrumbs()}</header>;
}

function renderAt(path: string) {
	const root = createRootRoute({
		component: () => (
			<>
				<Breadcrumbs />
				<Outlet />
			</>
		),
	});
	const area = createRoute({ getParentRoute: () => root, path: "/area", staticData: { crumb: "Area" } });
	const plain = createRoute({ getParentRoute: () => area, path: "/plain", staticData: { crumb: "Plain" } });
	const headed = createRoute({ getParentRoute: () => area, path: "/headed", staticData: { crumb: "Headed" }, component: Headed });
	const router = createRouter({
		routeTree: root.addChildren([area.addChildren([plain, headed])]),
		history: createMemoryHistory({ initialEntries: [path] }),
	});
	render(<RouterProvider router={router} />);
	return router;
}

describe("Breadcrumbs", () => {
	it("are left out when the trail has one item", async () => {
		const router = renderAt("/area");
		await router.load();
		expect(screen.queryByRole("navigation", { name: "Breadcrumb" })).not.toBeInTheDocument();
	});

	it("show the whole trail from the shell when the page does not take them", async () => {
		renderAt("/area/plain");
		expect(await screen.findByRole("navigation", { name: "Breadcrumb" })).toHaveTextContent("AreaPlain");
	});

	it("show once, inside the header of a page that takes them", async () => {
		renderAt("/area/headed");
		const trail = await screen.findByRole("navigation", { name: "Breadcrumb" });
		expect(screen.getAllByRole("navigation", { name: "Breadcrumb" })).toHaveLength(1);
		expect(trail.closest("header")).not.toBeNull();
	});
});
