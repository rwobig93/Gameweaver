import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import { axeViolations } from "@/test/axe";
import { type MetricsHistory, metricsApi } from "./api";
import { MetricsPanel } from "./MetricsPanel";
import { appendLive, MAX_POINTS, type SeriesPoint, toPoint } from "./series";

const topics = new Map<string, (payload: EventPayload, seq: number) => void>();

vi.mock("@/lib/ws/useTopic", () => ({
	useTopic: (topic: string | null, onEvent: (payload: EventPayload, seq: number) => void) => {
		if (topic) {
			topics.set(topic, onEvent);
		}
		return { kind: "live", lastSeenAt: 1 };
	},
}));

function wrap(children: ReactNode) {
	return <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>{children}</QueryClientProvider>;
}

function history(over: Partial<MetricsHistory> = {}): MetricsHistory {
	return {
		range: "1h",
		step_secs: 60,
		network_available: false,
		points: [
			{ at: "2026-01-01T10:00:00Z", cpu_percent: 10, memory_bytes: 1024 ** 3, players: 2 },
			{ at: "2026-01-01T10:01:00Z", cpu_percent: 30, memory_bytes: 2 * 1024 ** 3, players: 4 },
		],
		...over,
	};
}

afterEach(() => {
	topics.clear();
	vi.restoreAllMocks();
});

describe("MetricsPanel", () => {
	it("names each chart, summarizes it and hides network when unavailable", async () => {
		vi.spyOn(metricsApi, "history").mockResolvedValue(history());
		render(wrap(<MetricsPanel serverId="s1" />));
		expect(await screen.findByRole("img", { name: "CPU use" })).toBeInTheDocument();
		expect(screen.getByRole("img", { name: "Memory" })).toBeInTheDocument();
		expect(screen.getByRole("img", { name: "Players" })).toBeInTheDocument();
		expect(screen.queryByRole("img", { name: "Network" })).toBeNull();
		expect(screen.getByText("CPU: current 30.0%, average 20.0%, maximum 30.0%")).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
	});

	it("shows the network chart when the host accounts it", async () => {
		vi.spyOn(metricsApi, "history").mockResolvedValue(
			history({
				network_available: true,
				points: [{ at: "2026-01-01T10:00:00Z", cpu_percent: 1, memory_bytes: 1, net_rx_bytes_per_sec: 2048, net_tx_bytes_per_sec: null }],
			}),
		);
		render(wrap(<MetricsPanel serverId="s1" />));
		expect(await screen.findByRole("img", { name: "Network" })).toBeInTheDocument();
	});

	it("switches a chart to its table", async () => {
		const user = userEvent.setup();
		vi.spyOn(metricsApi, "history").mockResolvedValue(history());
		render(wrap(<MetricsPanel serverId="s1" />));
		await screen.findByRole("img", { name: "CPU use" });
		await user.click(screen.getAllByRole("switch", { name: "Show as table" })[0] as HTMLElement);
		expect(screen.queryByRole("img", { name: "CPU use" })).toBeNull();
		expect(screen.getByRole("table", { name: "CPU use" })).toBeInTheDocument();
		expect(screen.getAllByRole("row")).toHaveLength(3);
	});

	it("fetches the chosen range", async () => {
		const user = userEvent.setup();
		const spy = vi.spyOn(metricsApi, "history").mockResolvedValue(history());
		render(wrap(<MetricsPanel serverId="s1" />));
		await screen.findByRole("img", { name: "CPU use" });
		await user.click(screen.getByRole("button", { name: "24 hours" }));
		await waitFor(() => expect(spy).toHaveBeenCalledWith("s1", "24h"));
		expect(screen.getByRole("button", { name: "24 hours" })).toHaveAttribute("aria-pressed", "true");
	});

	it("extends the series with live samples", async () => {
		vi.spyOn(metricsApi, "history").mockResolvedValue(
			history({ points: [{ at: new Date(Date.now() - 60_000).toISOString(), cpu_percent: 10, memory_bytes: 1 }] }),
		);
		render(wrap(<MetricsPanel serverId="s1" />));
		await screen.findByRole("img", { name: "CPU use" });
		act(() => {
			topics.get("server:s1")?.({ type: "server_metrics", at: new Date().toISOString(), cpu_tenths: 900, memory_bytes: 1 }, 1);
		});
		expect(await screen.findByText("CPU: current 90.0%, average 50.0%, maximum 90.0%")).toBeInTheDocument();
	});
});

describe("appendLive", () => {
	const base: SeriesPoint = toPoint({ at: "2026-01-01T10:00:00Z", cpu_percent: 1, memory_bytes: 1 });
	const sample = (at: string): Extract<EventPayload, { type: "server_metrics" }> => ({ type: "server_metrics", at, cpu_tenths: 10, memory_bytes: 2 });

	it("ignores samples on long ranges and stale samples", () => {
		expect(appendLive([base], sample("2026-01-01T10:00:30Z"), "24h")).toHaveLength(1);
		expect(appendLive([base], sample("2026-01-01T09:59:00Z"), "1h")).toHaveLength(1);
	});

	it("drops points that left the window and stays bounded", () => {
		expect(appendLive([base], sample("2026-01-01T10:10:00Z"), "5m")).toHaveLength(1);
		const many = Array.from({ length: MAX_POINTS }, (_, i) => ({ ...base, at: base.at + i }));
		expect(appendLive(many, sample("2026-01-01T10:00:30Z"), "1h")).toHaveLength(MAX_POINTS);
	});
});
