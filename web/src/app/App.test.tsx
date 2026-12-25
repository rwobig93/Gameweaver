import { RouterProvider } from "@tanstack/react-router";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { sessionClient } from "@/features/shell";
import { fakeSession } from "@/test/session";
import { AppProviders } from "./providers";
import { createMemoryRouter } from "./router";

function respondWith(status: number, body?: unknown): void {
	vi.stubGlobal(
		"fetch",
		vi.fn(async () => new Response(body === undefined ? null : JSON.stringify(body), { status, headers: { "content-type": "application/json" } })),
	);
}

function renderAt(path: string) {
	const router = createMemoryRouter([path]);
	render(
		<AppProviders>
			<RouterProvider router={router} />
		</AppProviders>,
	);
	return router;
}

describe("app shell routing", () => {
	beforeEach(() => {
		sessionClient.invalidate();
		window.localStorage.clear();
	});
	afterEach(() => vi.unstubAllGlobals());

	it("sends an anonymous deep link to sign-in and keeps the return path", async () => {
		respondWith(401, { code: "unauthorized", message: "Sign in", request_id: "r1" });
		const router = renderAt("/servers/new?step=2");
		expect(await screen.findByRole("heading", { name: "Sign in" })).toBeInTheDocument();
		expect(router.state.location.pathname).toBe("/login");
		expect(router.state.location.search).toEqual({ return_to: "/servers/new?step=2" });
	});

	it("renders the shell without a one-item breadcrumb and with a gated navigation for a signed-in user", async () => {
		respondWith(200, fakeSession());
		renderAt("/");
		expect(await screen.findByRole("heading", { name: "Dashboard", level: 1 })).toBeInTheDocument();
		expect(screen.queryByRole("navigation", { name: "Breadcrumb" })).not.toBeInTheDocument();
		expect(screen.getByRole("link", { name: "Dashboard" })).toBeInTheDocument();
		expect(screen.queryByRole("link", { name: "Admin" })).not.toBeInTheDocument();
		await waitFor(() => expect(document.title).toBe("Dashboard - Gameweaver"));
	});

	it("shows the not-found page inside the shell for an unknown path", async () => {
		respondWith(200, fakeSession());
		renderAt("/nowhere");
		expect(await screen.findByRole("heading", { name: "Page not found" })).toBeInTheDocument();
		expect(document.title).toBe("Not found - Gameweaver");
	});

	it("opens the settings drawer from the avatar", async () => {
		respondWith(200, fakeSession());
		renderAt("/");
		await userEvent.click(await screen.findByRole("button", { name: /Account and settings for Ada Lovelace/ }));
		const dialog = await screen.findByRole("dialog", { name: "Settings" });
		expect(dialog).toHaveTextContent("ada@example.test");
		expect(screen.getByRole("button", { name: "Log out" })).toBeInTheDocument();
	});
});
