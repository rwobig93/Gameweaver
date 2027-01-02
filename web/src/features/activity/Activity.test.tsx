import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { Toaster } from "@/components/ui";
import { api } from "@/lib/api/client";
import { axeViolations } from "@/test/axe";
import { ActivityPage } from "./ActivityPage";
import type { ActivityRow } from "./api";

const router = vi.hoisted(() => ({ search: {} as Record<string, unknown>, navigate: vi.fn() }));

vi.mock("@tanstack/react-router", () => ({
	useRouterState: () => [],
	useRouteContext: () => ({}),
	useSearch: () => router.search,
	useRouter: () => ({ state: { location: { search: router.search } }, navigate: router.navigate }),
	Link: ({ to, params, search: _, children }: { to: string; params: Record<string, string>; search?: unknown; children: ReactNode }) => (
		<a href={Object.values(params).reduce((path, value) => path.replace(/\$\w+/, value), to)}>{children}</a>
	),
}));

function row(over: Partial<ActivityRow>): ActivityRow {
	return {
		id: "a1",
		kind: "server_start",
		state: "failed",
		host_id: "h1",
		host_name: "Box",
		server_id: "s1",
		server_name: "Alpha",
		cancelable: false,
		created_at: "2030-01-01T00:00:00.000Z",
		phase: null,
		percent: null,
		message: null,
		error_code: null,
		...over,
	} as ActivityRow;
}

function page(items: ActivityRow[]) {
	const get = vi.spyOn(api, "GET").mockResolvedValue({ data: { items, total: items.length }, response: new Response() } as never);
	const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	const view = render(
		<QueryClientProvider client={client}>
			<Toaster>
				<ActivityPage />
			</Toaster>
		</QueryClientProvider>,
	);
	return { get, view, client };
}

describe("ActivityPage", () => {
	beforeEach(() => {
		router.search = {};
		router.navigate.mockReset();
	});
	afterEach(() => vi.restoreAllMocks());

	it("links rows to their server and host, without a link for a name the caller cannot see", async () => {
		const { view } = page([row({}), row({ id: "a2", server_id: "s2", server_name: null, host_name: null })]);
		const rows = within(await screen.findByRole("list", { name: "Activity" })).getAllByRole("listitem");
		expect(within(rows[0] as HTMLElement).getByRole("link", { name: "Alpha" })).toHaveAttribute("href", "/servers/s1");
		expect(within(rows[0] as HTMLElement).getByRole("link", { name: "Box" })).toHaveAttribute("href", "/hosts/h1");
		expect(within(rows[1] as HTMLElement).queryByRole("link")).toBeNull();
		expect(within(rows[1] as HTMLElement).getByText("Server not available")).toBeInTheDocument();
		expect(await axeViolations(view.container)).toEqual([]);
	});

	it("shows what a queued install waits for", async () => {
		page([
			row({ kind: "server_install", state: "queued", phase: "waiting_for_game_file", cancelable: true }),
			row({ id: "a2", kind: "server_install", state: "queued", phase: "downloading_game_file", percent: 40, cancelable: true }),
		]);
		const rows = within(await screen.findByRole("list", { name: "Activity" }));
		const steps = rows.getAllByRole("list", { name: "Phases" });
		expect(steps[0]).toHaveTextContent("Waiting for game file");
		expect(steps[1]).toHaveTextContent("Downloading game file");
		expect(rows.getAllByRole("progressbar")[1]).toHaveAttribute("value", "40");
		expect(rows.getAllByRole("button", { name: /^Cancel Server install/ })).toHaveLength(2);
	});

	it("sends the filters of the address and leaves short lookups out until asked", async () => {
		router.search = { state: "failed", since: "24h" };
		const { get } = page([]);
		await screen.findByText("No matching activity");
		expect(get).toHaveBeenCalledWith("/api/v1/activity", {
			params: { query: expect.objectContaining({ "filter[state]": "failed", "filter[since]": "24h", "filter[lookups]": "false" }) },
		});
		await userEvent.click(screen.getByRole("switch", { name: "Show short lookups" }));
		expect(router.navigate).toHaveBeenCalledWith({ search: { state: "failed", since: "24h", lookups: "shown" }, replace: false });
	});

	it("keeps the list and says so when a later read fails", async () => {
		const { get, client } = page([row({})]);
		await screen.findByRole("list", { name: "Activity" });
		get.mockRejectedValue(new Error("down"));
		await act(() => client.refetchQueries());
		expect(await screen.findByText(/could not be refreshed and may be out of date/)).toBeInTheDocument();
		expect(screen.getByRole("list", { name: "Activity" })).toBeInTheDocument();
		get.mockResolvedValue({ data: { items: [row({})], total: 1 }, response: new Response() } as never);
		await userEvent.click(screen.getByRole("button", { name: "Retry" }));
		await waitFor(() => expect(screen.queryByText(/could not be refreshed/)).toBeNull());
	});
});
