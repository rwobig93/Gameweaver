import type { Page, Route, WebSocketRoute } from "@playwright/test";
import type { components } from "../../src/lib/api/gen/schema";
import type { EventPayload } from "../../src/lib/protocol/gen/browser/EventPayload";
import { type ArtKind, gameArtwork } from "./art";
import { type SessionOptions, sessionBody } from "./session";

type Schemas = components["schemas"];
type Server = Schemas["ServerView"];
type Host = Schemas["HostDetail"];
type Game = Schemas["GameView"];
type Job = Schemas["JobView"];
type Run = Schemas["RunView"];
type Activity = Schemas["ActivityView"] & { host_name: string | null; server_name: string | null };

const NOW = "2026-12-01T10:00:00Z";
const EPOCH = "e2e-epoch";

export const IDS = {
	host: "00000000-0000-4000-8000-0000000000a1",
	game: "00000000-0000-4000-8000-0000000000c1",
	server: "00000000-0000-4000-8000-0000000000b1",
	user: "u1",
	run: "00000000-0000-4000-8000-0000000000e1",
} as const;

export interface Request {
	method: string;
	path: string;
	query: URLSearchParams;
	body: unknown;
}

type Reply = { status?: number; json?: unknown; text?: string; contentType?: string };
type Handler = (request: Request, match: RegExpMatchArray) => Reply | Promise<Reply> | undefined;

const page1 = <T>(items: T[]) => ({ items, page: 1, per_page: 200, total: items.length, next_cursor: null });

/**
 * An in-memory Gameweaver the browser talks to: the REST routes the S5 pages use plus the live socket. No Woven can
 * enroll against the test server, so these specs answer for it; tests mutate the world and push events through `emit`.
 */
export class World {
	public readonly requests: Request[] = [];
	public readonly unhandled: string[] = [];
	public session: SessionOptions;
	/** False answers the session with 401, as for a visitor who has not signed in. */
	public signedIn = true;
	public hosts: Host[] = [];
	public games: Game[] = [];
	public servers: Server[] = [];
	public activities: Activity[] = [];
	public jobs: Job[] = [];
	public runs: Run[] = [];
	public runLines: Schemas["JobLogLine"][] = [];
	public grantedVerbs: string[] | null = null;
	public ownerOfServers = true;
	public consoleLines: Array<{ at: number; seq: number; stream: string; text: string }> = [];
	public readonly consoleInputs: unknown[] = [];
	private readonly handlers: Array<{ method: string; pattern: RegExp; handler: Handler }> = [];
	private readonly sockets = new Set<{ ws: WebSocketRoute; topics: Set<string> }>();
	private readonly sequence = new Map<string, number>();

	public constructor(
		private readonly page: Page,
		session: SessionOptions = {},
	) {
		this.session = { admin: true, ...session };
		this.hosts = [this.makeHost("Alpha")];
		this.games = [this.makeGame("Minecraft")];
		this.servers = [this.makeServer("Survival", "running")];
		this.runs = [this.makeRun("steam.sync")];
		this.runLines = [{ seq: 1, at: NOW, level: "info", text: "Reading the server list" }];
		this.jobs = [
			this.makeJob("steam.sync", "Add the dedicated servers of the game catalog from Steam"),
			this.makeJob("audit.retention", "Delete old audit events"),
		];
		this.defaults();
	}

	//#region Seeds

	public makeHost(name: string, id: string = IDS.host): Host {
		return {
			arch: "x86_64",
			certificate_expires_at: null,
			connected_at: NOW,
			created_at: NOW,
			enabled: true,
			failed_versions: [],
			id,
			install_kind: "package",
			inventory: null,
			inventory_at: null,
			last_connection_error: null,
			last_seen_at: NOW,
			metrics: null,
			name,
			os: "linux",
			owner_id: null,
			port_ranges: "27000-27100",
			protocol: 1,
			status: "online",
			target: "x86_64-unknown-linux-gnu",
			update: {
				fallback: false,
				fallback_reason: null,
				notes_url: null,
				previously_failed: false,
				reason: null,
				source: null,
				state: "up_to_date",
				version: null,
			},
			update_available: false,
			visibility: "visible",
			warnings: [],
			woven_version: "1.0.0",
		} as Host;
	}

	public makeGame(name: string, id: string = IDS.game): Game {
		return {
			catalog_entry_id: null,
			text_origins: null,
			managed_by: "local",
			cover_image: { custom_type: null, source: null, url: null },
			cover_image_url: "",
			created_at: NOW,
			default_profile_id: null,
			description: "",
			developers: [],
			genres: [],
			header_image: { custom_type: null, source: null, url: null },
			header_image_url: "",
			id,
			latest_version: "1.0",
			latest_version_checked_at: null,
			name,
			publishers: [],
			slug: name.toLowerCase(),
			source_kind: "manual",
			steam_app_id: null,
			steam_server_app_id: null,
			store_url: "",
			supports_linux: true,
			supports_windows: true,
			updated_at: NOW,
		};
	}

	public makeServer(name: string, state: string, id: string = IDS.server): Server {
		return {
			actual_state: state,
			admin_password_set: false,
			build_version: "1.0",
			available_version: null,
			config_revision: 1,
			created_at: NOW,
			generated_passwords: [],
			missing_values: [],
			missing_variables: [],
			license: null,
			value_help: [],
			degraded_steps: [],
			deleting: false,
			desired_state: state === "running" ? "running" : "stopped",
			eula_accepted_at: null,
			eula_accepted_by: null,
			favorite: true,
			game_id: IDS.game,
			host_id: IDS.host,
			id,
			is_private: false,
			max_players: 16,
			memory_max_mb: 4096,
			memory_min_mb: 1024,
			name,
			override_profile_id: id,
			owner_id: IDS.user,
			password_set: false,
			ports: { game: 27015, peer: null, query: 27016, rcon: null } as Server["ports"],
			game_token_set: false,
			rcon_password_set: false,
			shared_profile_id: null,
			state_changed_at: NOW,
			state_reason: "user",
			updated_at: NOW,
			version: 1,
		};
	}

	public makeActivity(state: string, id: string): Activity {
		return {
			actor_id: IDS.user,
			attempt: 1,
			cancelable: false,
			completed_after_expiry: false,
			created_at: NOW,
			error_code: null,
			finished_at: state === "failed" ? NOW : null,
			host_id: IDS.host,
			host_name: "Alpha",
			id,
			kind: "server_start",
			max_attempts: 1,
			message: null,
			percent: null,
			phase: null,
			server_id: IDS.server,
			server_name: "Survival",
			started_at: NOW,
			state,
			target_id: null,
			updated_at: NOW,
		};
	}

	/** A run that is in the middle of its work. */
	public makeRun(job: string, id: string = IDS.run): Run {
		return {
			counters: { added: 3 },
			done: 30,
			finished_at: null,
			id,
			job,
			log_dropped: 0,
			log_lines: 1,
			message: "",
			outcome: "running",
			progress_at: NOW,
			stage: "Reading servers",
			started_at: NOW,
			started_by: { id: IDS.user, name: "ada" },
			total: 120,
			trigger: "manual",
		};
	}

	public makeJob(name: string, description: string): Job {
		const last = this.runs.find((entry) => entry.job === name) ?? null;
		return {
			default_schedule: "daily 04:00",
			description,
			enabled: true,
			last_run: last,
			name,
			next_run: NOW,
			overridden: false,
			running: last?.outcome === "running",
			schedule: "daily 04:00",
		};
	}

	/** The catalog state before anything was published, which is what a new server reports. */
	public catalogStatus(): Schemas["CatalogStatusView"] {
		return {
			status: "not_published",
			message: "",
			last_run_at: NOW,
			last_success_at: null,
			failures: 0,
			built_in: true,
			used_site: null,
			sequence: 0,
			created_at: null,
			commit: "",
			key_id: "",
			games: 1,
			skipped: [],
			sites: [],
		};
	}

	/** Gives the game its own cover and header pictures, served by the mocked image route. */
	public giveArt(game: Game): void {
		const image = (kind: ArtKind): Game["cover_image"] => ({ custom_type: null, source: "steam", url: `/api/v1/games/${game.id}/images/${kind}?v=1` });
		game.cover_image = image("cover");
		game.header_image = image("header");
	}

	public server(id: string = IDS.server): Server {
		const found = this.servers.find((entry) => entry.id === id);
		if (!found) {
			throw new Error(`no server ${id}`);
		}
		return found;
	}

	//#endregion

	//#region Routes

	/** The entries whose `value` is one of the comma-separated `filter[key]` of the request; all without the filter. */
	private filtered<T>(items: T[], request: Request, key: string, value: (item: T) => string): T[] {
		const wanted = request.query.get(`filter[${key}]`);
		const named = wanted === "open" ? ["queued", "dispatched", "acked", "running"] : wanted?.split(",");
		return named ? items.filter((item) => named.includes(value(item))) : items;
	}

	/** Adds or overrides an API route; later routes win over earlier ones. */
	public route(method: string, pattern: RegExp, handler: Handler): void {
		this.handlers.unshift({ method, pattern, handler });
	}

	private defaults(): void {
		const summary = () => {
			const servers = this.servers;
			const attention = servers
				.filter((entry) => entry.actual_state === "crashed")
				.map((entry) => ({
					at: entry.state_changed_at,
					entity_id: entry.id,
					entity_kind: "server",
					kind: "server_crashed",
					name: entry.name,
					reason: entry.state_reason ?? "crashed",
					status: "crashed",
				}));
			const count = (...states: string[]) => servers.filter((entry) => states.includes(entry.actual_state)).length;
			const hosts = (status: string) => this.hosts.filter((entry) => entry.status === status).length;
			const activities = (...states: string[]) => this.activities.filter((entry) => states.includes(entry.state)).length;
			return {
				attention,
				failed_activities_24h: activities("failed"),
				hosts: { offline: hosts("offline"), online: hosts("online"), total: this.hosts.length, update_available: 0 },
				running_activities: activities("queued", "dispatched", "acked", "running"),
				servers: {
					crashed: count("crashed", "failed"),
					running: count("running"),
					stopped: count("stopped"),
					total: servers.length,
					updating: count("installing", "updating"),
				},
			};
		};
		this.route("GET", /^\/dashboard\/summary$/, () => ({ json: summary() }));
		this.route("GET", /^\/jobs$/, () => ({ json: this.jobs }));
		this.route("GET", /^\/jobs\/([^/]+)\/runs$/, (_, m) => ({ json: page1(this.runs.filter((entry) => entry.job === m[1])) }));
		const run = (id: string | undefined, answer: (found: Run) => Reply): Reply => {
			const found = this.runs.find((entry) => entry.id === id);
			return found ? answer(found) : { status: 404, json: this.error("not_found", "no such run") };
		};
		this.route("GET", /^\/jobs\/runs\/([^/]+)$/, (_, m) => run(m[1], (found) => ({ json: found })));
		this.route("GET", /^\/jobs\/runs\/([^/]+)\/log$/, (request, m) =>
			run(m[1], () => ({ json: { lines: this.runLines.filter((line) => line.seq > Number(request.query.get("after") ?? 0)), more: false } })),
		);
		this.route("GET", /^\/servers$/, (request) => ({ json: page1(this.filtered(this.servers, request, "state", (entry) => entry.actual_state)) }));
		this.route("GET", /^\/servers\/([^/]+)$/, (_, m) => {
			const found = this.servers.find((entry) => entry.id === m[1]);
			return found ? { json: found } : { status: 404, json: this.error("not_found", "no such server") };
		});
		this.route("GET", /^\/servers\/([^/]+)\/permissions$/, () => ({
			json: {
				admin: this.session.admin ?? false,
				owner: this.ownerOfServers,
				verbs: this.grantedVerbs ?? [],
			},
		}));
		this.route("GET", /^\/servers\/([^/]+)\/effective-config$/, (_, m) => ({
			json: {
				game_id: IDS.game,
				issues: [],
				warnings: [],
				applies_at_start: false,
				update_needed: false,
				resolved: { resources: [], launch: [] },
				server_id: m[1],
				shared_profile_id: null,
			},
		}));
		this.route("GET", /^\/servers\/([^/]+)\/(activity|backups|schedules|mods)$/, () => ({ json: page1([]) }));
		this.route("GET", /^\/activity$/, (request) => ({ json: page1(this.filtered(this.activities, request, "state", (entry) => entry.state)) }));
		this.route("GET", /^\/servers\/([^/]+)\/console$/, (_, m) => ({
			json: {
				epoch: EPOCH,
				gaps: [],
				last_seq: this.consoleLines.at(-1)?.seq ?? 0,
				lines: this.consoleLines,
				topic: `console:${m[1]}`,
				topic_seq: 0,
				truncated: false,
			},
		}));
		this.route("POST", /^\/servers\/([^/]+)\/console$/, (request) => {
			this.consoleInputs.push(request.body);
			return { status: 204 };
		});
		this.route("GET", /^\/games$/, () => ({ json: page1(this.games) }));
		this.route("GET", /^\/games\/([^/]+)$/, (_, m) => {
			const found = this.games.find((entry) => entry.id === m[1]);
			return found ? { json: found } : { status: 404, json: this.error("not_found", "no such game") };
		});
		this.route("GET", /^\/games\/([^/]+)\/images\/(cover|header)$/, (_, m) => {
			const kind = m[2] as ArtKind;
			const game = this.games.find((entry) => entry.id === m[1]);
			const image = kind === "cover" ? game?.cover_image : game?.header_image;
			return image?.url ? { contentType: "image/svg+xml", text: gameArtwork(kind) } : { status: 404, json: this.error("not_found", "no image") };
		});
		this.route("GET", /^\/hosts$/, (request) => ({ json: page1(this.filtered(this.hosts, request, "status", (entry) => entry.status)) }));
		this.route("GET", /^\/hosts\/([^/]+)$/, (_, m) => {
			const found = this.hosts.find((entry) => entry.id === m[1]);
			return found ? { json: found } : { status: 404, json: this.error("not_found", "no such host") };
		});
		this.route("GET", /^\/profiles$/, () => ({ json: page1([]) }));
		this.route("GET", /^\/catalog\/builtins$/, () => ({ json: [] }));
		this.route("GET", /^\/catalog\/updates$/, () => ({ json: [] }));
		this.route("GET", /^\/catalog\/status$/, () => ({ json: this.catalogStatus() }));
		this.route("GET", /^\/games\/([^/]+)\/discovery$/, (_, m) => ({
			json: { game_id: m[1], default_profile_id: null, default_profile_version: null, launch_missing_for: [], reports: [] },
		}));
		this.route("GET", /^\/(servers|hosts)\/([^/]+)\/watch$/, () => ({ json: { owner: false, watching: false } }));
		this.route("GET", /^\/me\/preferences$/, () => ({
			json: {
				theme: null,
				gamer_mode: false,
				motion: "system",
				drawer_open: false,
				density: "comfortable",
				timezone: null,
				custom_themes: [null, null, null],
				avatar_etag: null,
			},
		}));
		this.route("GET", /^\/notifications$/, () => ({ json: { items: [], next_before: null, unread: 0 } }));
		this.route("GET", /^\/me\/currency$/, () => ({ json: { balance: 0, enabled: false, entries: [], name: "", total: 0 } }));
		const lifecycle = (state: string, desired: string) => (_: Request, m: RegExpMatchArray) => {
			const found = this.server(m[1]);
			found.desired_state = desired;
			found.actual_state = state;
			found.state_reason = "user";
			found.version += 1;
			this.emit(`server:${found.id}`, {
				type: "server_state",
				state,
				desired_state: desired,
				reason: "user",
				deleting: false,
				removed: false,
				at: new Date().toISOString(),
			});
			return { status: 202, json: { activity_id: "a-1" } };
		};
		this.route("POST", /^\/servers\/([^/]+)\/start$/, lifecycle("starting", "running"));
		this.route("POST", /^\/servers\/([^/]+)\/stop$/, lifecycle("stopping", "stopped"));
		this.route("POST", /^\/servers\/([^/]+)\/restart$/, lifecycle("starting", "running"));
	}

	public error(code: string, message: string): { code: string; message: string; request_id: string } {
		return { code, message, request_id: "req-e2e" };
	}

	private async dispatch(route: Route): Promise<void> {
		const request = route.request();
		const url = new URL(request.url());
		const path = url.pathname.replace(/^\/api\/v1/, "");
		let body: unknown;
		try {
			body = request.postDataJSON();
		} catch {
			body = undefined;
		}
		const entry: Request = { method: request.method(), path, query: url.searchParams, body };
		this.requests.push(entry);
		if (path === "/session") {
			await route.fulfill(this.signedIn ? { json: sessionBody(this.session) } : { status: 401, json: this.error("unauthorized", "Sign in") });
			return;
		}
		for (const { method, pattern, handler } of this.handlers) {
			const match = method === entry.method ? path.match(pattern) : null;
			if (!match) {
				continue;
			}
			const reply = await handler(entry, match);
			if (reply) {
				await route.fulfill(
					reply.text !== undefined
						? { status: reply.status ?? 200, body: reply.text, contentType: reply.contentType ?? "text/plain" }
						: { status: reply.status ?? 200, ...(reply.json === undefined ? {} : { json: reply.json }) },
				);
				return;
			}
		}
		this.unhandled.push(`${entry.method} ${path}`);
		await route.fulfill({ status: 404, json: this.error("not_found", `no mock for ${entry.method} ${path}`) });
	}

	//#endregion

	//#region Live socket

	private attach(ws: WebSocketRoute): void {
		const connection = { ws, topics: new Set<string>() };
		this.sockets.add(connection);
		ws.onMessage((raw) => {
			const message = JSON.parse(String(raw)) as { type: string; topic?: string };
			if (message.type === "subscribe" && message.topic) {
				connection.topics.add(message.topic);
				ws.send(JSON.stringify({ type: "subscribed", topic: message.topic, seq: this.sequence.get(message.topic) ?? 0, epoch: EPOCH }));
			} else if (message.type === "unsubscribe" && message.topic) {
				connection.topics.delete(message.topic);
			} else if (message.type === "ping") {
				ws.send(JSON.stringify({ type: "pong" }));
			}
		});
		ws.onClose(() => this.sockets.delete(connection));
	}

	/** Sends one event to every open socket subscribed to the topic. */
	public emit(topic: string, payload: EventPayload): void {
		const seq = (this.sequence.get(topic) ?? 0) + 1;
		this.sequence.set(topic, seq);
		for (const { ws, topics } of this.sockets) {
			if (topics.has(topic)) {
				ws.send(JSON.stringify({ type: "event", topic, seq, payload }));
			}
		}
	}

	/** Whether any open socket subscribes to the topic. */
	public subscribed(topic: string): boolean {
		return [...this.sockets].some(({ topics }) => topics.has(topic));
	}

	//#endregion

	public async install(): Promise<void> {
		await this.page.routeWebSocket(/\/api\/ws$/, (ws) => this.attach(ws));
		await this.page.route("**/api/v1/**", (route) => this.dispatch(route));
	}

	/** Server crash as the host reports it: the world changes first, then the event goes out. */
	public crash(id: string = IDS.server): void {
		const found = this.server(id);
		found.actual_state = "crashed";
		found.state_reason = "crash";
		found.state_changed_at = new Date().toISOString();
		this.emit(`server:${id}`, {
			type: "server_state",
			state: "crashed",
			desired_state: "running",
			reason: "crash",
			deleting: false,
			removed: false,
			at: found.state_changed_at,
		});
	}
}
