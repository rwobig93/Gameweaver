import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "@/components/ui";
import { axeViolations } from "@/test/axe";
import { WatchToggle } from "./WatchToggle";
import { type WatchState, watchApi } from "./watchApi";

function renderToggle(kind: "servers" | "hosts") {
	const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	return render(
		<QueryClientProvider client={client}>
			<Toaster>
				<WatchToggle kind={kind} id="e1" name="Alpha" />
			</Toaster>
		</QueryClientProvider>,
	);
}

afterEach(() => vi.restoreAllMocks());

describe.each(["servers", "hosts"] as const)("WatchToggle on %s", (kind) => {
	it("watches and stops watching", async () => {
		const user = userEvent.setup();
		vi.spyOn(watchApi, "get").mockResolvedValue({ watching: false, owner: false } as WatchState);
		const set = vi.spyOn(watchApi, "set").mockImplementation(async (_kind, _id, watching) => ({ watching, owner: false }) as WatchState);
		const view = renderToggle(kind);

		const button = await screen.findByRole("button", { name: "Watch Alpha" });
		expect(button).toHaveAttribute("aria-pressed", "false");
		expect(await axeViolations(view.container)).toEqual([]);
		await user.click(button);
		expect(set).toHaveBeenCalledWith(kind, "e1", true);
		const watching = await screen.findByRole("button", { name: "Stop watching Alpha" });
		expect(watching).toHaveAttribute("aria-pressed", "true");
		expect(watching).toHaveTextContent("Watching");

		await user.click(watching);
		await waitFor(() => expect(set).toHaveBeenLastCalledWith(kind, "e1", false));
		expect(await screen.findByRole("button", { name: "Watch Alpha" })).toHaveAttribute("aria-pressed", "false");
	});

	it("shows owners a fixed state without a button", async () => {
		vi.spyOn(watchApi, "get").mockResolvedValue({ watching: false, owner: true } as WatchState);
		renderToggle(kind);

		expect(await screen.findByText("Owner - always notified")).toBeInTheDocument();
		expect(screen.queryByRole("button")).toBeNull();
	});
});
