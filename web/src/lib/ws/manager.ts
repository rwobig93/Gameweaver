import type { QueryClient } from "@tanstack/react-query";
import { queriesForTopic } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import { Observable } from "@/lib/Observable";
import type { ClientMessage } from "@/lib/protocol/gen/browser/ClientMessage";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import type { ServerMessage } from "@/lib/protocol/gen/browser/ServerMessage";

//#region Types

export type RefusedReason = "session_ended" | "mfa_outstanding";

/** Connection phase plus the last time the server was heard from. */
export type ConnectionState = { lastSeenAt: number | null } & (
	| { kind: "connecting" }
	| { kind: "live" }
	| { kind: "reconnecting"; attempt: number; nextAt: number }
	| { kind: "refused"; reason: RefusedReason }
	| { kind: "offline"; reason: "network" | "hidden" }
);

type Phase = ConnectionState extends infer S ? (S extends unknown ? Omit<S, "lastSeenAt"> : never) : never;

/** Receives what happens on one topic. */
export interface TopicListener {
	onEvent: (payload: EventPayload, seq: number) => void;
	/** The server confirmed the subscription, also after a reconnect; what is read now misses nothing later. */
	onSubscribed?: () => void;
	/** Events were missed; the mapped queries are already invalidated. */
	onResync?: () => void;
	/** The server ended the subscription because access was withdrawn. */
	onDenied?: () => void;
}

/** The part of the browser `WebSocket` the manager uses; tests provide a mock. */
export interface SocketLike {
	readyState: number;
	onopen: ((event: unknown) => void) | null;
	onmessage: ((event: { data: unknown }) => void) | null;
	onclose: ((event: { code: number }) => void) | null;
	onerror: ((event: unknown) => void) | null;
	send(data: string): void;
	close(code?: number): void;
}

export interface WsManagerOptions {
	url: () => string;
	createSocket: (url: string) => SocketLike;
	queryClient: QueryClient;
	/** Returns a number in [0, 1); injected so tests control the jitter. */
	random?: () => number;
	now?: () => number;
}

interface TopicState {
	listeners: Set<TopicListener>;
	lastSeq: number | undefined;
	epoch: string | undefined;
	denied: boolean;
}

//#endregion

//#region Constants

export const SOCKET_OPEN = 1;
export const BACKOFF_BASE_MS = 1000;
export const BACKOFF_MAX_MS = 30_000;
export const PING_INTERVAL_MS = 20_000;
export const HIDDEN_PAUSE_MS = 5 * 60_000;
const CLOSE_SESSION_ENDED = 4401;
const CLOSE_MFA_OUTSTANDING = 4403;

//#endregion

/** The single `/api/ws` connection of the tab: shared subscriptions, backoff with full jitter, resume by sequence number. */
export class WsManager {
	readonly #state = new Observable<ConnectionState>({ kind: "connecting", lastSeenAt: null });
	readonly #topics = new Map<string, TopicState>();
	readonly #options: Required<WsManagerOptions>;
	#socket: SocketLike | null = null;
	#users = 0;
	#lastSeenAt: number | null = null;
	#attempt = 0;
	#reconnectTimer: ReturnType<typeof setTimeout> | undefined;
	#pingTimer: ReturnType<typeof setInterval> | undefined;
	#hiddenTimer: ReturnType<typeof setTimeout> | undefined;

	public constructor(options: WsManagerOptions) {
		this.#options = { random: Math.random, now: Date.now, ...options };
	}

	public get state(): Observable<ConnectionState> {
		return this.#state;
	}

	/** Upper bound of the delay before attempt number `attempt` (1 based). */
	public static backoffCap(attempt: number): number {
		return Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * 2 ** Math.max(0, attempt - 1));
	}

	//#region Life cycle

	/** Opens the connection; calls are counted so one user releasing it does not close the socket for the others. */
	public start(): () => void {
		this.#users += 1;
		if (this.#users === 1) {
			globalThis.document?.addEventListener("visibilitychange", this._onVisibility);
			globalThis.addEventListener?.("online", this._onOnline);
			globalThis.addEventListener?.("offline", this._onOffline);
			this._connect();
		}
		let released = false;
		return () => {
			if (!released) {
				released = true;
				this.#users -= 1;
				if (this.#users === 0) {
					this._shutdown();
				}
			}
		};
	}

	private _shutdown(): void {
		globalThis.document?.removeEventListener("visibilitychange", this._onVisibility);
		globalThis.removeEventListener?.("online", this._onOnline);
		globalThis.removeEventListener?.("offline", this._onOffline);
		this._clearTimers();
		this._detach();
		this.#attempt = 0;
		this.#state.set({ kind: "connecting", lastSeenAt: this.#lastSeenAt });
	}

	/** Skips the backoff wait and tries now; also the way out of the refused state. */
	public retryNow(): void {
		if (this.#users === 0) {
			return;
		}
		clearTimeout(this.#reconnectTimer);
		this._detach();
		this._connect();
	}

	//#endregion

	//#region Topics

	public subscribe(topic: string, listener: TopicListener): () => void {
		let entry = this.#topics.get(topic);
		if (!entry) {
			entry = { listeners: new Set(), lastSeq: undefined, epoch: undefined, denied: false };
			this.#topics.set(topic, entry);
		}
		entry.listeners.add(listener);
		if (entry.listeners.size === 1) {
			this._sendSubscribe(topic, entry);
		}
		return () => {
			const current = this.#topics.get(topic);
			if (!current) {
				return;
			}
			current.listeners.delete(listener);
			if (current.listeners.size === 0) {
				this.#topics.delete(topic);
				this._send({ type: "unsubscribe", topic });
			}
		};
	}

	//#endregion

	//#region Connection

	private _connect(): void {
		if (this.#users === 0) {
			return;
		}
		if (globalThis.navigator?.onLine === false) {
			this._setPhase({ kind: "offline", reason: "network" });
			return;
		}
		this._setPhase({ kind: "connecting" });
		const socket = this.#options.createSocket(this.#options.url());
		this.#socket = socket;
		socket.onopen = () => {
			if (this.#socket !== socket) {
				return;
			}
			this.#attempt = 0;
			this._setPhase({ kind: "live" });
			this._touch();
			for (const [topic, entry] of this.#topics) {
				this._sendSubscribe(topic, entry);
			}
			clearInterval(this.#pingTimer);
			this.#pingTimer = setInterval(() => this._send({ type: "ping" }), PING_INTERVAL_MS);
		};
		socket.onmessage = (event) => {
			if (this.#socket === socket) {
				this._receive(event.data);
			}
		};
		socket.onclose = (event) => {
			if (this.#socket === socket) {
				this._closed(event.code);
			}
		};
		socket.onerror = () => undefined;
	}

	private _closed(code: number): void {
		this.#socket = null;
		clearInterval(this.#pingTimer);
		if (this.#users === 0) {
			return;
		}
		if (code === CLOSE_SESSION_ENDED || code === CLOSE_MFA_OUTSTANDING) {
			this._setPhase({ kind: "refused", reason: code === CLOSE_SESSION_ENDED ? "session_ended" : "mfa_outstanding" });
			return;
		}
		this._scheduleReconnect();
	}

	private _scheduleReconnect(): void {
		if (globalThis.navigator?.onLine === false) {
			this._setPhase({ kind: "offline", reason: "network" });
			return;
		}
		this.#attempt += 1;
		const delay = this.#options.random() * WsManager.backoffCap(this.#attempt);
		this._setPhase({ kind: "reconnecting", attempt: this.#attempt, nextAt: this.#options.now() + delay });
		clearTimeout(this.#reconnectTimer);
		this.#reconnectTimer = setTimeout(() => this._connect(), delay);
	}

	private _detach(): void {
		const socket = this.#socket;
		this.#socket = null;
		clearInterval(this.#pingTimer);
		if (socket) {
			socket.onopen = null;
			socket.onmessage = null;
			socket.onclose = null;
			socket.onerror = null;
			socket.close();
		}
	}

	private _clearTimers(): void {
		clearTimeout(this.#reconnectTimer);
		clearTimeout(this.#hiddenTimer);
		clearInterval(this.#pingTimer);
	}

	private _setPhase(phase: Phase): void {
		this.#state.set({ ...phase, lastSeenAt: this.#lastSeenAt } as ConnectionState);
	}

	private _touch(): void {
		this.#lastSeenAt = this.#options.now();
	}

	private _send(message: ClientMessage): void {
		if (this.#socket?.readyState === SOCKET_OPEN) {
			this.#socket.send(JSON.stringify(message));
		}
	}

	private _sendSubscribe(topic: string, entry: TopicState): void {
		if (entry.denied) {
			return;
		}
		const resume = entry.lastSeq !== undefined && entry.epoch !== undefined ? { since_seq: entry.lastSeq, epoch: entry.epoch } : {};
		this._send({ type: "subscribe", topic, ...resume });
	}

	//#endregion

	//#region Incoming messages

	private _receive(data: unknown): void {
		if (typeof data !== "string") {
			return;
		}
		let message: ServerMessage;
		try {
			message = JSON.parse(data) as ServerMessage;
		} catch {
			return;
		}
		this._touch();
		switch (message.type) {
			case "subscribed": {
				const entry = this.#topics.get(message.topic);
				if (entry) {
					entry.epoch = message.epoch;
					entry.lastSeq ??= message.seq;
					for (const listener of entry.listeners) {
						listener.onSubscribed?.();
					}
				}
				break;
			}
			case "event": {
				const entry = this.#topics.get(message.topic);
				if (!entry || (entry.lastSeq !== undefined && message.seq <= entry.lastSeq)) {
					break;
				}
				entry.lastSeq = message.seq;
				for (const listener of entry.listeners) {
					listener.onEvent(message.payload, message.seq);
				}
				break;
			}
			case "resync_required": {
				const entry = this.#topics.get(message.topic);
				if (!entry) {
					break;
				}
				entry.lastSeq = message.seq;
				for (const key of queriesForTopic(message.topic)) {
					void this.#options.queryClient.invalidateQueries({ queryKey: key });
				}
				for (const listener of entry.listeners) {
					listener.onResync?.();
				}
				break;
			}
			case "unsubscribed":
				this._deny(message.topic);
				break;
			case "error":
				if (message.topic !== undefined && message.code === "forbidden") {
					this._deny(message.topic);
				}
				break;
			case "pong":
				break;
		}
	}

	private _deny(topic: string): void {
		const entry = this.#topics.get(topic);
		if (!entry) {
			return;
		}
		entry.denied = true;
		entry.lastSeq = undefined;
		for (const listener of entry.listeners) {
			listener.onDenied?.();
		}
	}

	//#endregion

	//#region Page visibility and network

	private readonly _onVisibility = (): void => {
		if (globalThis.document.hidden) {
			clearTimeout(this.#hiddenTimer);
			this.#hiddenTimer = setTimeout(() => {
				clearTimeout(this.#reconnectTimer);
				this._detach();
				this._setPhase({ kind: "offline", reason: "hidden" });
			}, HIDDEN_PAUSE_MS);
			return;
		}
		clearTimeout(this.#hiddenTimer);
		const phase = this.#state.value;
		if (phase.kind === "offline" && phase.reason === "hidden") {
			this.#attempt = 0;
			this._connect();
		}
	};

	private readonly _onOnline = (): void => {
		const phase = this.#state.value;
		if (phase.kind === "offline" && phase.reason === "network") {
			this.#attempt = 0;
			this._connect();
		}
	};

	private readonly _onOffline = (): void => {
		clearTimeout(this.#reconnectTimer);
		this._detach();
		this._setPhase({ kind: "offline", reason: "network" });
	};

	//#endregion
}

export const wsManager = new WsManager({
	url: () => `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/api/ws`,
	createSocket: (url) => new WebSocket(url) as unknown as SocketLike,
	queryClient,
});
