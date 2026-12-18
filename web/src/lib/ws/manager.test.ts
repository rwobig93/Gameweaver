import { QueryClient } from "@tanstack/react-query";
import { BACKOFF_MAX_MS, type ConnectionState, PING_INTERVAL_MS, type SocketLike, WsManager } from "./manager";

class MockSocket implements SocketLike {
	public readyState = 0;
	public onopen: ((event: unknown) => void) | null = null;
	public onmessage: ((event: { data: unknown }) => void) | null = null;
	public onclose: ((event: { code: number }) => void) | null = null;
	public onerror: ((event: unknown) => void) | null = null;
	public readonly sent: Array<Record<string, unknown>> = [];

	public send(data: string): void {
		this.sent.push(JSON.parse(data) as Record<string, unknown>);
	}

	public close(): void {
		this.readyState = 3;
	}

	public open(): void {
		this.readyState = 1;
		this.onopen?.({});
	}

	public receive(message: unknown): void {
		this.onmessage?.({ data: JSON.stringify(message) });
	}

	public drop(code = 1006): void {
		this.readyState = 3;
		this.onclose?.({ code });
	}
}

function setup(random = () => 0.5) {
	const sockets: MockSocket[] = [];
	const queryClient = new QueryClient();
	const manager = new WsManager({
		url: () => "ws://test/api/ws",
		createSocket: () => {
			const socket = new MockSocket();
			sockets.push(socket);
			return socket;
		},
		queryClient,
		random,
	});
	return { manager, sockets, queryClient, last: () => sockets[sockets.length - 1] as MockSocket };
}

const reconnecting = (manager: WsManager): Extract<ConnectionState, { kind: "reconnecting" }> => {
	const state = manager.state.value;
	if (state.kind !== "reconnecting") {
		throw new Error(`expected reconnecting, got ${state.kind}`);
	}
	return state;
};

const releases: Array<() => void> = [];
const begin = (manager: WsManager): void => {
	releases.push(manager.start());
};

describe("WsManager", () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => {
		for (const release of releases.splice(0)) {
			release();
		}
		vi.useRealTimers();
	});

	it("becomes live on open and subscribes topics", () => {
		const { manager, last } = setup();
		manager.subscribe("system", { onEvent: () => undefined });
		begin(manager);
		expect(manager.state.value.kind).toBe("connecting");
		last().open();
		expect(manager.state.value.kind).toBe("live");
		expect(last().sent).toEqual([{ type: "subscribe", topic: "system" }]);
	});

	it("keeps reconnect delays inside the exponential full-jitter bounds", () => {
		const { manager, last, sockets } = setup(() => 0.999999);
		begin(manager);
		for (let attempt = 1; attempt <= 8; attempt += 1) {
			last().drop();
			const state = reconnecting(manager);
			const cap = Math.min(BACKOFF_MAX_MS, 1000 * 2 ** (attempt - 1));
			expect(state.attempt).toBe(attempt);
			expect(state.nextAt - Date.now()).toBeLessThanOrEqual(cap);
			expect(state.nextAt - Date.now()).toBeGreaterThanOrEqual(0);
			vi.advanceTimersByTime(cap);
			expect(sockets).toHaveLength(attempt + 1);
		}
		last().drop();
		expect(reconnecting(manager).nextAt - Date.now()).toBeLessThanOrEqual(BACKOFF_MAX_MS);
	});

	it("draws a jittered delay below the cap and resets the attempts after a successful open", () => {
		const { manager, last } = setup(() => 0.25);
		begin(manager);
		last().drop();
		expect(reconnecting(manager).nextAt - Date.now()).toBe(250);
		vi.advanceTimersByTime(250);
		last().open();
		last().drop();
		expect(reconnecting(manager).attempt).toBe(1);
	});

	it("resubscribes with since_seq and epoch after a reconnect", () => {
		const { manager, last } = setup();
		manager.subscribe("server:a", { onEvent: () => undefined });
		begin(manager);
		last().open();
		last().receive({ type: "subscribed", topic: "server:a", seq: 4, epoch: "e1" });
		last().receive({ type: "event", topic: "server:a", seq: 5, payload: {} });
		last().drop();
		vi.advanceTimersByTime(BACKOFF_MAX_MS);
		last().open();
		expect(last().sent).toEqual([{ type: "subscribe", topic: "server:a", since_seq: 5, epoch: "e1" }]);
	});

	it("skips replayed events at or below the last sequence", () => {
		const { manager, last } = setup();
		const onEvent = vi.fn();
		manager.subscribe("system", { onEvent });
		begin(manager);
		last().open();
		last().receive({ type: "event", topic: "system", seq: 1, payload: {} });
		last().receive({ type: "event", topic: "system", seq: 1, payload: {} });
		last().receive({ type: "event", topic: "system", seq: 2, payload: {} });
		expect(onEvent).toHaveBeenCalledTimes(2);
	});

	it("invalidates the mapped queries on resync_required and moves the position", () => {
		const { manager, last, queryClient } = setup();
		const invalidate = vi.spyOn(queryClient, "invalidateQueries");
		const onResync = vi.fn();
		manager.subscribe("notifications:u1", { onEvent: () => undefined, onResync });
		begin(manager);
		last().open();
		last().receive({ type: "subscribed", topic: "notifications:u1", seq: 1, epoch: "e1" });
		last().receive({ type: "resync_required", topic: "notifications:u1", seq: 40 });
		expect(invalidate).toHaveBeenCalledWith({ queryKey: ["notifications"] });
		expect(onResync).toHaveBeenCalledTimes(1);
		last().drop();
		vi.advanceTimersByTime(BACKOFF_MAX_MS);
		last().open();
		expect(last().sent[0]).toMatchObject({ since_seq: 40 });
	});

	it("pings every 20 seconds while open", () => {
		const { manager, last } = setup();
		begin(manager);
		last().open();
		vi.advanceTimersByTime(PING_INTERVAL_MS * 2);
		expect(last().sent.filter((message) => message.type === "ping")).toHaveLength(2);
	});

	it("stops reconnecting when the server ends the session or demands the second factor", () => {
		const { manager, last, sockets } = setup();
		begin(manager);
		last().open();
		last().drop(4401);
		expect(manager.state.value).toMatchObject({ kind: "refused", reason: "session_ended" });
		vi.advanceTimersByTime(BACKOFF_MAX_MS * 2);
		expect(sockets).toHaveLength(1);
		manager.retryNow();
		last().open();
		last().drop(4403);
		expect(manager.state.value).toMatchObject({ kind: "refused", reason: "mfa_outstanding" });
	});

	it("does not resubscribe a topic the server denied", () => {
		const { manager, last } = setup();
		const onDenied = vi.fn();
		manager.subscribe("jobs", { onEvent: () => undefined, onDenied });
		begin(manager);
		last().open();
		last().receive({ type: "unsubscribed", topic: "jobs", reason: "forbidden" });
		expect(onDenied).toHaveBeenCalledTimes(1);
		last().drop();
		vi.advanceTimersByTime(BACKOFF_MAX_MS);
		last().open();
		expect(last().sent).toEqual([]);
	});

	it("sends unsubscribe when the last listener leaves", () => {
		const { manager, last } = setup();
		begin(manager);
		last().open();
		const first = manager.subscribe("system", { onEvent: () => undefined });
		const second = manager.subscribe("system", { onEvent: () => undefined });
		first();
		expect(last().sent).toEqual([{ type: "subscribe", topic: "system" }]);
		second();
		expect(last().sent.at(-1)).toEqual({ type: "unsubscribe", topic: "system" });
	});

	it("pauses after five minutes hidden and resumes when visible", () => {
		const { manager, last, sockets } = setup();
		begin(manager);
		last().open();
		let hidden = true;
		Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
		document.dispatchEvent(new Event("visibilitychange"));
		vi.advanceTimersByTime(4 * 60_000);
		expect(manager.state.value.kind).toBe("live");
		vi.advanceTimersByTime(60_000);
		expect(manager.state.value).toMatchObject({ kind: "offline", reason: "hidden" });
		hidden = false;
		document.dispatchEvent(new Event("visibilitychange"));
		expect(sockets).toHaveLength(2);
		expect(manager.state.value.kind).toBe("connecting");
	});
});
