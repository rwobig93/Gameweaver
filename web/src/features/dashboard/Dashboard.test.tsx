import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { ApiError } from "@/lib/api/errors";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import { axeViolations } from "@/test/axe";
import { type DashboardSummary, dashboardApi, type GameItem, type HostItem, type ServerItem } from "./api";
import { DashboardPage } from "./DashboardPage";
import { HostCard } from "./HostCard";
import { useStableOrder } from "./Live";

const topics = new Map<string, (payload: EventPayload, seq: number) => void>();

vi.mock("@/lib/ws/useTopic", () => ({
	useTopic: (topic: string | null, onEvent: (payload: EventPayload, seq: number) => void) => {
		if (topic) {
			topics.set(topic, onEvent);
		}
		return { kind: "live", lastSeenAt: 1 };
	},
}));

vi.mock("@tanstack/react-router", () => ({
	useRouterState: () => [],
	useRouteContext: () => ({}),
	Link: ({
		to,
		search,
		params,
		children,
		...rest
	}: {
		to: string;
		search?: Record<string, string>;
		params?: Record<string, string>;
		children?: ReactNode;
	}) => (
		<a
			href={`${Object.values(params ?? {}).reduce((path, value) => path.replace(/\$\w+/, value), to)}${search && Object.keys(search).length > 0 ? `?${new URLSearchParams(search)}` : ""}`}
			{...rest}
		>
			{children}
		</a>
	),
}));

const noImage = { url: null, source: null, custom_type: null };
const game = { id: "g1", name: "Valheim", cover_image: noImage, header_image: noImage } as GameItem;

function server(over: Partial<ServerItem>): ServerItem {
	return { id: "s1", name: "Alpha", game_id: "g1", actual_state: "stopped", host_id: "h1", favorite: false, ...over } as ServerItem;
}

function host(over: Partial<HostItem>): HostItem {
	return { id: "h1", name: "Box", status: "online", os: "linux", arch: "x86_64", last_seen_at: null, ...over } as HostItem;
}

function summary(over: Partial<DashboardSummary> = {}): DashboardSummary {
	return {
		servers: { total: 3, running: 1, stopped: 1, crashed: 1, updating: 0 },
		hosts: { total: 1, online: 1, offline: 0, update_available: 0 },
		running_activities: 0,
		failed_activities_24h: 0,
		attention: [],
		...over,
	};
}

function wrap(children: ReactNode) {
	const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

function stub(data: { summary?: DashboardSummary; favorites?: ServerItem[]; owned?: ServerItem[]; hosts?: HostItem[] }) {
	vi.spyOn(dashboardApi, "summary").mockResolvedValue(data.summary ?? summary());
	vi.spyOn(dashboardApi, "servers").mockImplementation(async (scope) => (scope === "favorites" ? (data.favorites ?? []) : (data.owned ?? [])));
	vi.spyOn(dashboardApi, "hosts").mockResolvedValue(data.hosts ?? []);
	vi.spyOn(dashboardApi, "games").mockResolvedValue([game]);
	vi.spyOn(dashboardApi, "hostLoad").mockResolvedValue({ cpuPercent: 40, memoryUsedBytes: 2 * 1024 ** 3, memoryTotalBytes: 8 * 1024 ** 3 });
}

describe("DashboardPage", () => {
	afterEach(() => {
		vi.restoreAllMocks();
		topics.clear();
	});

	it("shows counts, the attention reason with a restart action, and the card sections", async () => {
		const act1 = vi.spyOn(dashboardApi, "act").mockResolvedValue();
		stub({
			summary: summary({
				attention: [
					{
						kind: "server_crashed",
						entity_kind: "server",
						entity_id: "s2",
						name: "Beta",
						status: "crashed",
						reason: "The server crashed (crash)",
						at: null,
					},
				],
			}),
			favorites: [server({ id: "s1", name: "Alpha", actual_state: "running", favorite: true })],
			owned: [server({ id: "s2", name: "Beta", actual_state: "crashed" })],
			hosts: [host({})],
		});
		render(wrap(<DashboardPage />));

		const attention = await screen.findByRole("list", { name: "Needs attention" });
		expect(within(attention).getByText("The server crashed: the process ended unexpectedly")).toBeInTheDocument();
		expect(within(screen.getByRole("list", { name: "Summary" })).getByText("Crashed servers")).toBeInTheDocument();

		await userEvent.click(within(attention).getByRole("button", { name: "Restart Beta" }));
		expect(act1).toHaveBeenCalledWith("s2", "restart");

		const favorites = (await screen.findByRole("heading", { name: "Favorites" })).closest("section") as HTMLElement;
		expect(within(favorites).getByText("Alpha")).toBeInTheDocument();
		expect(within(favorites).queryByText("Beta")).toBeNull();
		expect(within(favorites).getByText("Running")).toBeInTheDocument();
		expect(within(favorites).getByRole("button", { name: "Stop Alpha" })).toBeInTheDocument();
		expect(await screen.findByText("CPU 40%")).toBeInTheDocument();
	});

	it("links every tile to the list it counts, and issue titles to their page", async () => {
		stub({
			summary: summary({
				attention: [
					{ kind: "activity_failed", entity_kind: "server", entity_id: "s9", name: "Gamma", status: "failed", reason: "boom", at: null },
					{ kind: "host_offline", entity_kind: "host", entity_id: "h9", name: "Delta", status: "offline", reason: "x", at: null },
				],
			}),
		});
		render(wrap(<DashboardPage />));
		const tiles = within(await screen.findByRole("list", { name: "Summary" })).getAllByRole("link");
		expect(tiles.map((tile) => tile.getAttribute("href"))).toEqual([
			"/servers?state=running",
			"/servers?state=stopped",
			"/servers?state=crashed%2Cfailed",
			"/servers?state=installing%2Cupdating",
			"/hosts?status=online",
			"/hosts?status=offline",
			"/activity?state=open",
			"/activity?state=failed&since=24h",
		]);
		expect(tiles[3]).toHaveAccessibleName("0 Updating servers, show these servers");
		expect(tiles[3]).toHaveAccessibleDescription("installing or updating");
		const issues = screen.getByRole("list", { name: "Needs attention" });
		expect(within(issues).getByRole("link", { name: "Gamma" })).toHaveAttribute("href", "/servers/s9?tab=activity");
		expect(within(issues).getByRole("link", { name: /^View ?Gamma$/ })).toHaveAttribute("href", "/servers/s9?tab=activity");
		expect(within(issues).getByRole("link", { name: "Delta" })).toHaveAttribute("href", "/hosts/h9");
	});

	it("asks favorites only for favorited servers", async () => {
		stub({});
		render(wrap(<DashboardPage />));
		await screen.findByText("Mark a server as a favorite to pin it here.");
		expect(dashboardApi.servers).toHaveBeenCalledWith("favorites");
		expect(dashboardApi.servers).toHaveBeenCalledWith("owned");
	});

	it("shows the empty states for a fresh user and has no accessibility violations", async () => {
		stub({
			summary: summary({
				servers: { total: 0, running: 0, stopped: 0, crashed: 0, updating: 0 },
				hosts: { total: 0, online: 0, offline: 0, update_available: 0 },
			}),
		});
		const { container } = render(wrap(<DashboardPage />));
		expect(await screen.findByRole("link", { name: "Add your first host" })).toHaveAttribute("href", "/hosts");
		expect(screen.getByRole("link", { name: "Create a server" })).toHaveAttribute("href", "/servers/new");
		expect(screen.getByText("Nothing needs attention")).toBeInTheDocument();
		expect(await axeViolations(container)).toEqual([]);
	});

	it("refetches the summary when a server topic reports a state change", async () => {
		stub({ favorites: [server({ actual_state: "running" })] });
		render(wrap(<DashboardPage />));
		await screen.findByText("Alpha");
		const before = vi.mocked(dashboardApi.summary).mock.calls.length;
		act(() =>
			topics.get("server:s1")?.(
				{ type: "server_state", state: "crashed", desired_state: "running", deleting: false, removed: false, at: "2030-01-01T00:00:00.000Z" },
				1,
			),
		);
		await waitFor(() => expect(vi.mocked(dashboardApi.summary).mock.calls.length).toBeGreaterThan(before));
	});

	it("reports a failed load with a retry", async () => {
		stub({});
		vi.spyOn(dashboardApi, "summary").mockRejectedValue(new ApiError(500, "internal", "Something broke", "req-1"));
		render(wrap(<DashboardPage />));
		expect(await screen.findByText("Something broke")).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
	});
});

describe("HostCard", () => {
	afterEach(() => vi.restoreAllMocks());

	it("overlays when the host went offline and says how long it has been down", () => {
		const lastSeen = Date.parse("2030-01-01T10:00:00.000Z");
		render(wrap(<HostCard host={host({ status: "offline", last_seen_at: "2030-01-01T10:00:00.000Z" })} now={() => lastSeen + 90 * 60_000} />));
		expect(screen.getByRole("status")).toHaveTextContent(/Went offline at .* \(down for 1 h 30 min\)/);
		expect(screen.getByText("Offline")).toBeInTheDocument();
	});

	it("updates the gauges from live samples", async () => {
		stub({});
		render(wrap(<HostCard host={host({})} />));
		await screen.findByText("CPU 40%");
		act(() =>
			topics.get("host:h1")?.(
				{
					type: "host_metrics",
					at: "x",
					cpu_tenths: 755,
					memory_used_bytes: 1024 ** 3,
					memory_total_bytes: 2 * 1024 ** 3,
					net_rx_bytes_per_sec: 0,
					net_tx_bytes_per_sec: 0,
				},
				1,
			),
		);
		expect(screen.getByText("CPU 76%")).toBeInTheDocument();
	});
});

describe("useStableOrder", () => {
	it("keeps the order while held and follows new data after release", () => {
		const first = [{ id: "a" }, { id: "b" }];
		const { result, rerender } = renderHook(({ items }) => useStableOrder(items), { initialProps: { items: first } });
		act(() => result.current.holdProps.onMouseEnter());
		rerender({ items: [{ id: "b" }, { id: "a" }] });
		expect(result.current.ordered.map((i) => i.id)).toEqual(["a", "b"]);
		act(() => result.current.holdProps.onMouseLeave());
		expect(result.current.ordered.map((i) => i.id)).toEqual(["b", "a"]);
	});
});
