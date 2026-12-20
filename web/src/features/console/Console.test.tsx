import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import { axeViolations } from "@/test/axe";
import { consoleApi } from "./api";
import type { ConsoleItem } from "./buffer";
import { CommandInput } from "./CommandInput";
import { ConsoleView } from "./ConsoleView";
import { LogList } from "./LogList";
import { useConsoleStream } from "./useConsoleStream";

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
	const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

function lines(texts: string[], first = 1): ConsoleItem[] {
	return texts.map((text, i) => ({ kind: "line", id: `l${first + i}`, seq: first + i, at: 0, stream: "stdout", text }));
}

afterEach(() => {
	topics.clear();
	vi.restoreAllMocks();
});

describe("LogList", () => {
	it("renders markup as literal text and removes bidi overrides", () => {
		render(<LogList items={lines(["<script>alert(1)</script>", "a‮b"])} label="Console" />);
		const log = screen.getByRole("log", { name: "Console" });
		expect(log).toHaveAttribute("aria-live", "off");
		expect(log.querySelector("script")).toBeNull();
		expect(log).toHaveTextContent("<script>alert(1)</script>");
		expect(log.textContent).not.toContain("‮");
	});

	it("links only http and https with a safe rel", () => {
		render(<LogList items={lines(["see https://example.com/x and javascript:alert(1)"])} label="Console" />);
		const links = screen.getAllByRole("link");
		expect(links).toHaveLength(1);
		expect(links[0]).toHaveAttribute("rel", "noopener noreferrer");
		expect(links[0]).toHaveAttribute("href", "https://example.com/x");
	});

	it("highlights search matches and can show only matching lines", async () => {
		const user = userEvent.setup();
		render(<LogList items={lines(["alpha", "beta", "Alpha again"])} label="Console" />);
		await user.type(screen.getByRole("searchbox", { name: "Search output" }), "alpha");
		expect(document.querySelectorAll("mark")).toHaveLength(2);
		await user.click(screen.getByRole("switch", { name: "Matches only" }));
		expect(screen.getByRole("log")).not.toHaveTextContent("beta");
	});

	it("renders a gap marker", () => {
		render(<LogList items={[{ kind: "gap", id: "g", afterSeq: 1, lost: 12 }]} label="Console" />);
		expect(screen.getByText("12 lines skipped")).toBeInTheDocument();
	});

	it("pauses when scrolled up, counts new lines and resumes with Jump to latest", async () => {
		const user = userEvent.setup();
		const { rerender } = render(<LogList items={lines(["a", "b"])} total={2} label="Console" />);
		const log = screen.getByRole("log");
		Object.defineProperty(log, "scrollHeight", { configurable: true, value: 1000 });
		Object.defineProperty(log, "clientHeight", { configurable: true, value: 100 });
		log.scrollTop = 0;
		fireEvent.scroll(log);
		expect(screen.getByRole("button", { name: "Jump to latest" })).toBeInTheDocument();
		expect(screen.getByRole("status")).toHaveTextContent("Paused");
		rerender(<LogList items={lines(["a", "b", "c", "d", "e"])} total={5} label="Console" />);
		await user.click(screen.getByRole("button", { name: "Jump to latest (3 new)" }));
		expect(screen.queryByRole("button", { name: /Jump to latest/ })).toBeNull();
		expect(screen.getByRole("status")).toHaveTextContent("Following");
		expect(log.scrollTop).toBe(1000);
	});

	it("has no accessibility violations", async () => {
		render(<LogList items={lines(["a"])} label="Console" />);
		expect(await axeViolations()).toEqual([]);
	});
});

describe("CommandInput", () => {
	it("is disabled with the reason for a user without write access", async () => {
		render(wrap(<CommandInput serverId="s1" running canWrite={false} />));
		const input = screen.getByRole("textbox", { name: "Console command" });
		expect(input).toBeDisabled();
		expect(screen.getByText("You need the console write permission to send commands")).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
	});

	it("is disabled with the reason while the server is stopped", () => {
		render(wrap(<CommandInput serverId="s1" running={false} canWrite />));
		expect(screen.getByRole("textbox")).toBeDisabled();
		expect(screen.getByText("Start the server to send commands")).toBeInTheDocument();
	});

	it("sends on Enter, browses history and leaves on Escape", async () => {
		const user = userEvent.setup();
		const input = vi.spyOn(consoleApi, "input").mockResolvedValue();
		const onLeave = vi.fn();
		render(wrap(<CommandInput serverId="s1" running canWrite onLeave={onLeave} />));
		const box = screen.getByRole("textbox");
		await user.type(box, "say hi{Enter}");
		await waitFor(() => expect(input).toHaveBeenCalledWith("s1", "say hi", undefined));
		await waitFor(() => expect(box).toHaveValue(""));
		await user.type(box, "{ArrowUp}");
		expect(box).toHaveValue("say hi");
		await user.type(box, "{ArrowDown}");
		expect(box).toHaveValue("");
		await user.type(box, "{Escape}");
		expect(onLeave).toHaveBeenCalled();
	});

	it("targets a launch step and hides RCON for it", async () => {
		const user = userEvent.setup();
		const input = vi.spyOn(consoleApi, "input").mockResolvedValue();
		render(wrap(<CommandInput serverId="s1" step="build" running canWrite rconAvailable />));
		expect(screen.queryByRole("switch", { name: "RCON" })).toBeNull();
		await user.type(screen.getByRole("textbox"), "go{Enter}");
		await waitFor(() => expect(input).toHaveBeenCalledWith("s1", "go", "build"));
	});

	it("sends through RCON and reports the reply", async () => {
		const user = userEvent.setup();
		const rcon = vi.spyOn(consoleApi, "rcon").mockResolvedValue({ activity_id: "a", output: "pong", truncated: false });
		const onReply = vi.fn();
		render(wrap(<CommandInput serverId="s1" running canWrite rconAvailable onReply={onReply} />));
		await user.click(screen.getByRole("switch", { name: "RCON" }));
		await user.type(screen.getByRole("textbox", { name: "RCON command" }), "ping{Enter}");
		await waitFor(() => expect(onReply).toHaveBeenCalledWith("pong", false));
		expect(rcon).toHaveBeenCalledWith("s1", "ping");
	});
});

describe("ConsoleView", () => {
	function snapshot() {
		return {
			epoch: "e",
			topic: "console:s1",
			topic_seq: 1,
			last_seq: 1,
			truncated: false,
			lines: [{ seq: 1, at: 0, stream: "stdout" as const, text: "booted" }],
			gaps: [],
		};
	}

	it("loads the history, appends live lines and shows gap markers", async () => {
		vi.spyOn(consoleApi, "snapshot").mockResolvedValue(snapshot());
		render(wrap(<ConsoleView serverId="s1" serverName="Alpha" running canWrite />));
		expect(await screen.findByText("booted")).toBeInTheDocument();
		await act(async () => {
			topics.get("console:s1")?.({ type: "console_lines", first_seq: 2, lines: [{ at: 0, stream: "stdout", text: "joined" }] }, 1);
			topics.get("console:s1")?.({ type: "console_gap", after_seq: 2, lost: 4 }, 2);
			await Promise.resolve();
		});
		expect(screen.getByText("joined")).toBeInTheDocument();
		expect(screen.getByText("4 lines skipped")).toBeInTheDocument();
	});

	it("shows the step selector only for more than one stream and subscribes to the step topic", async () => {
		vi.spyOn(consoleApi, "snapshot").mockResolvedValue(snapshot());
		const single = render(wrap(<ConsoleView serverId="s1" running canWrite steps={[{ key: "main", label: "Server", primary: true }]} />));
		await screen.findByText("booted");
		expect(screen.queryByRole("combobox", { name: "Output of" })).toBeNull();
		single.unmount();
		render(
			wrap(
				<ConsoleView
					serverId="s1"
					running
					canWrite
					steps={[
						{ key: "main", label: "Server", primary: true },
						{ key: "build", label: "Build" },
					]}
				/>,
			),
		);
		expect(await screen.findByRole("combobox", { name: "Output of" })).toBeInTheDocument();
		expect(topics.has("console:s1")).toBe(true);
	});

	it("loads the history of a non-primary step from the REST snapshot", async () => {
		const read = vi.spyOn(consoleApi, "snapshot").mockImplementation(async (_id, _since, step) => ({
			...snapshot(),
			topic: step ? `console:s1:${step}` : "console:s1",
			lines: [{ seq: 1, at: 0, stream: "stdout" as const, text: step ? "compiled" : "booted" }],
		}));
		const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
		const { result } = renderHook(() => useConsoleStream("s1", "build"), {
			wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
		});
		await waitFor(() => expect(result.current.items).toHaveLength(1));
		expect(result.current.items[0]).toMatchObject({ text: "compiled" });
		expect(read).toHaveBeenCalledWith("s1", undefined, "build");
	});
});
