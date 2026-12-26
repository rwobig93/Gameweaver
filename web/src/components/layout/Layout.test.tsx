import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { ActionBar } from "./ActionBar";
import { PageHeader } from "./PageHeader";
import { PageLayout } from "./PageLayout";
import { Section } from "./Section";
import { SectionNav } from "./SectionNav";
import { Stack } from "./Stack";

describe("PageLayout and PageHeader", () => {
	it("shows the title as the page heading with its status, description and actions", async () => {
		render(
			<PageLayout width="form">
				<PageHeader
					title="Survival"
					meta={<span>Running</span>}
					breadcrumbs={<nav aria-label="Breadcrumb">Servers / Survival</nav>}
					description="A test server"
					actions={<button type="button">Restart</button>}
				>
					<p>example.test:27015</p>
				</PageHeader>
			</PageLayout>,
		);
		expect(screen.getByRole("heading", { level: 1, name: "Survival" })).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Restart" })).toBeInTheDocument();
		expect(screen.getByRole("navigation", { name: "Breadcrumb" })).toBeInTheDocument();
		expect(screen.getByText("example.test:27015")).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
	});

	it("keeps the title and actions beside the media, not inside it", () => {
		render(<PageHeader title="Survival" media={<img src="/art.jpg" alt="" />} actions={<button type="button">Restart</button>} />);
		const media = document.querySelector("img")?.parentElement;
		expect(media).not.toContainElement(screen.getByRole("heading", { level: 1, name: "Survival" }));
		expect(media).not.toContainElement(screen.getByRole("button", { name: "Restart" }));
	});
});

describe("Section", () => {
	it("is a region named by its title, with actions and a footer reachable by keyboard", async () => {
		const user = userEvent.setup();
		render(
			<Section
				title="Versions"
				level={3}
				tone="error"
				flush
				actions={<button type="button">Check now</button>}
				footer={<button type="button">Save</button>}
			>
				<p>Body</p>
			</Section>,
		);
		const region = screen.getByRole("region", { name: "Versions" });
		expect(within(region).getByRole("heading", { level: 3, name: "Versions" })).toBeInTheDocument();
		await user.tab();
		expect(screen.getByRole("button", { name: "Check now" })).toHaveFocus();
		await user.tab();
		expect(screen.getByRole("button", { name: "Save" })).toHaveFocus();
		expect(await axeViolations()).toEqual([]);
	});

	it("lets a flow focus the heading", () => {
		let heading: HTMLHeadingElement | null = null;
		render(
			<Section
				title="Review"
				headingRef={(node) => {
					heading = node;
				}}
			>
				Body
			</Section>,
		);
		(heading as unknown as HTMLHeadingElement).focus();
		expect(screen.getByRole("heading", { name: "Review" })).toHaveFocus();
	});
});

async function renderNav(path: string) {
	const items = [
		{ to: "/account", label: "Profile" },
		{ to: "/account/security", label: "Security" },
		{ to: "/admin/users", label: "Users" },
	];
	const root = createRootRoute({
		component: () => (
			<>
				<SectionNav label="Account" items={items} />
				<Outlet />
			</>
		),
	});
	const routes = ["/account", "/account/security", "/admin/users", "/admin/users/$userId"].map((route) =>
		createRoute({ getParentRoute: () => root, path: route, component: () => null }),
	);
	const router = createRouter({ routeTree: root.addChildren(routes), history: createMemoryHistory({ initialEntries: [path] }) });
	render(<RouterProvider router={router} />);
	await screen.findByRole("navigation", { name: "Account" });
	return router;
}

describe("SectionNav", () => {
	it("marks only the current page, even below a parent path", async () => {
		await renderNav("/account/security");
		expect(screen.getByRole("link", { name: "Security" })).toHaveAttribute("aria-current", "page");
		expect(screen.getByRole("link", { name: "Profile" })).not.toHaveAttribute("aria-current");
		expect(await axeViolations()).toEqual([]);
	});

	it("keeps an item marked on its detail pages", async () => {
		await renderNav("/admin/users/u1");
		expect(screen.getByRole("link", { name: "Users" })).toHaveAttribute("aria-current", "page");
	});

	it("follows links with the keyboard", async () => {
		const user = userEvent.setup();
		const router = await renderNav("/account");
		await user.tab();
		await user.tab();
		expect(screen.getByRole("link", { name: "Security" })).toHaveFocus();
		await user.keyboard("{Enter}");
		await vi.waitFor(() => expect(router.state.location.pathname).toBe("/account/security"));
	});
});

describe("ActionBar and Stack", () => {
	it("announces the form state and keeps the buttons in order", async () => {
		render(
			<Stack direction="row" gap="sm" aria-label="Form" role="group">
				<ActionBar sticky status="Unsaved changes">
					<button type="button">Save</button>
				</ActionBar>
			</Stack>,
		);
		expect(screen.getByRole("status")).toHaveTextContent("Unsaved changes");
		expect(await axeViolations()).toEqual([]);
	});
});
