import { IDS, type World } from "./world";

const AT = "2026-12-01T10:00:00Z";

export const SHOWCASE_IDS = {
	...IDS,
	otherUser: "u2",
	role: "r2",
	profile: "00000000-0000-4000-8000-0000000000d1",
	plainGame: "00000000-0000-4000-8000-0000000000c2",
} as const;

const page1 = <T>(items: T[]) => ({ items, page: 1, per_page: 50, total: items.length, next_cursor: null });

const USER = {
	id: SHOWCASE_IDS.otherUser,
	username: "grace",
	display_name: "Grace Hopper",
	email: "grace@example.test",
	email_verified: true,
	kind: "user",
	disabled: false,
	pending: false,
	mfa_enabled: true,
	admin: false,
	roles: ["User"],
	created_at: AT,
};

const ROLE = {
	id: SHOWCASE_IDS.role,
	name: "Operator",
	description: "Runs game servers",
	admin: false,
	builtin: false,
	require_mfa: false,
	verbs: ["server.view", "server.start"],
	version: 1,
};

const VERBS = [
	["server.view", "See game servers", "Servers"],
	["server.start", "Start game servers", "Servers"],
	["server.stop", "Stop game servers", "Servers"],
	["host.view", "See hosts", "Hosts"],
	["host.manage", "Change and remove hosts", "Hosts"],
];

const DEFINITION = {
	schema_version: 1,
	resources: [
		{
			key: "server-properties",
			kind: "properties",
			content: "key_value",
			path_linux: "server.properties",
			items: [
				{ key: "max-players", value: "16" },
				{ key: "motd", value: "Welcome" },
			],
		},
	],
	launch: [{ key: "server", executable: "start.sh", options: [] }],
};

/**
 * A mocked Gameweaver with something on every page: several servers, a game with art and one without, people, admin data
 * and fixed times. It is what the accessibility and visual specs look at.
 */
export class Showcase {
	public constructor(private readonly world: World) {}

	public install(): void {
		this.catalog();
		this.hosts();
		this.people();
		this.admin();
		this.account();
		this.server();
	}

	private get(pattern: RegExp, json: unknown): void {
		this.world.route("GET", pattern, () => ({ json }));
	}

	private hosts(): void {
		this.get(/^\/hosts\/[^/]+\/permissions$/, { admin: true, owner: false, verbs: [] });
	}

	private catalog(): void {
		const world = this.world;
		const [game] = world.games;
		if (game) {
			Object.assign(game, { name: "Aurora Valley", developers: ["Example Works"], publishers: ["Example Works"], genres: ["Survival", "Sandbox"] });
			world.giveArt(game);
		}
		world.games.push(world.makeGame("Basalt Frontier", SHOWCASE_IDS.plainGame));
		world.servers.push(
			{ ...world.makeServer("Creative", "stopped", "00000000-0000-4000-8000-0000000000b2"), game_id: SHOWCASE_IDS.plainGame, favorite: false },
			{ ...world.makeServer("Old world", "crashed", "00000000-0000-4000-8000-0000000000b3"), state_reason: "crash", favorite: false },
		);
		this.get(/^\/games\/[^/]+\/versions$/, []);
		this.get(/^\/games\/[^/]+\/files$/, []);
		world.route("GET", /^\/games\/[^/]+\/version-check$/, () => ({ status: 404, json: world.error("not_found", "no version check") }));
		this.get(/^\/games\/[^/]+\/discovery$/, {
			default_profile_id: null,
			default_profile_version: null,
			game_id: IDS.game,
			launch_missing_for: [],
			reports: [],
		});
		this.get(/^\/profiles\/[^/]+$/, {
			id: SHOWCASE_IDS.profile,
			name: "Survival defaults",
			kind: "shared",
			origin: "local",
			game_id: IDS.game,
			owner_id: IDS.user,
			definition: DEFINITION,
			schema_version: 1,
			version: 1,
			allow_auto_delete: false,
			review_required: false,
			created_at: AT,
			updated_at: AT,
		});
		world.route("POST", /^\/profiles\/preview$/, () => ({
			json: {
				game_id: IDS.game,
				issues: [],
				warnings: [],
				update_needed: false,
				resolved: { resources: [], launch: [] },
				server_id: null,
				shared_profile_id: null,
			},
		}));
	}

	private people(): void {
		this.get(/^\/users$/, page1([USER]));
		this.get(/^\/users\/lookup$/, [
			{ id: "u2", display_name: "Grace Hopper" },
			{ id: "u3", display_name: "Grady Booch" },
		]);
		this.get(/^\/users\/(?!lookup$)[^/]+$/, { manageable: true, user: USER });
		this.get(/^\/roles$/, [ROLE]);
		this.get(/^\/roles\/[^/]+$/, ROLE);
		this.get(/^\/permissions\/catalog$/, {
			levels: [],
			verbs: VERBS.map(([verb, description, group]) => ({ verb, description, group, scopes: ["global"] })),
		});
		this.get(/^\/invitations$/, [
			{ id: "i1", email: "new@example.test", roles: ["User"], invited_by: "Ada Lovelace", created_at: AT, expires_at: AT, expired: false },
		]);
		this.get(/^\/grants$/, [
			{
				id: "g1",
				principal_type: "user",
				principal_id: "u2",
				principal_name: "Grace Hopper",
				scope_type: "server",
				scope_id: IDS.server,
				permission: "server.view",
				owner: false,
				created_at: AT,
				created_by: IDS.user,
			},
		]);
	}

	private admin(): void {
		const setting = (key: string, type: string, value: unknown, description: string) => ({
			key,
			kind: type === "integer" ? { type, min: 0, max: 68719476736 } : { type },
			value,
			default: value,
			description,
			source: "default",
			read_only: false,
			read_only_reason: null,
			restart_required: false,
			admin_only: false,
			secret: false,
		});
		this.get(/^\/settings$/, {
			groups: [
				{
					name: "auth",
					settings: [
						setting("auth.registration_enabled", "bool", false, "Let people create their own accounts from the sign-in page"),
						setting("auth.sso_only", "bool", false, "Hide the local sign-in form"),
						setting("auth.stepup.updates", "bool", true, "Ask for a fresh second factor before changing or applying server updates"),
					],
				},
				{ name: "files", settings: [setting("files.max_upload_bytes", "integer", 2147483648, "Largest game file in bytes that can be uploaded")] },
				{
					name: "currency",
					settings: [
						setting("currency.enabled", "bool", false, "Charge a cost per game"),
						setting("currency.transfer_moves_cost", "bool", true, "Move the cost of a server to its new owner"),
					],
				},
			],
		});
		this.get(
			/^\/jobs$/,
			[
				["audit.retention", "Delete audit events older than audit.retention_days"],
				["updates.woven_auto_rollout", "Push the bundled Woven version to hosts in staged batches"],
			].map(([name, description]) => ({
				name,
				description,
				default_schedule: "daily 04:00",
				schedule: "daily 04:00",
				enabled: true,
				overridden: false,
				running: false,
				next_run: AT,
				last_run: { outcome: "succeeded", started_at: AT, finished_at: AT, message: "0 removed" },
			})),
		);
		this.get(/^\/ip-rules$/, {
			enabled: true,
			allowlist_mode: false,
			your_ip: "192.0.2.10",
			your_ip_local: false,
			local_bypassed_last_hour: 0,
			rules: [
				{
					id: "x1",
					action: "deny",
					cidr: "198.51.100.0/24",
					reason: "Repeated failed sign-ins",
					source: "manual",
					active: true,
					hits: 4,
					created_at: AT,
					created_by: IDS.user,
					created_by_name: "Ada Lovelace",
					expires_at: null,
				},
			],
		});
		this.get(/^\/audit$/, {
			items: [
				{
					id: "a1",
					at: AT,
					action: "server.start",
					actor_id: IDS.user,
					actor_display: "Ada Lovelace",
					actor_type: "user",
					outcome: "success",
					summary: "Started Survival",
					target_type: "server",
					target_id: IDS.server,
					ip: "192.0.2.10",
					request_id: "req-1",
					changes: null,
				},
			],
			next_cursor: null,
		});
		this.get(/^\/identity-providers$/, []);
		this.get(/^\/admin\/notification-channels$/, [
			{
				id: "ch1",
				name: "Operations",
				kind: "webhook",
				host: "hooks.example.test",
				enabled: true,
				events: [],
				owner_id: null,
				created_at: AT,
				status: { failed: 0, queued: 0, last_attempt_at: AT, last_success_at: AT, last_status: "200", last_error: null },
			},
		]);
		this.get(/^\/admin\/smtp\/status$/, { status: "verified", certificate_verification_off: false, outbox: { failed: 0, queued: 0, sent: 3 } });
		this.get(/^\/admin\/smtp\/outbox$/, []);
		this.get(/^\/updates\/status$/, {
			current_version: "1.0.0",
			install_kind: "package",
			maintenance: false,
			maintenance_reason: null,
			attempt: null,
			failed_versions: [],
			restores: [],
			check: {
				enabled: true,
				checked_at: AT,
				error: null,
				latest: null,
				result: null,
				source: null,
				fallback_reason: null,
				previously_failed: false,
				update_available: false,
			},
			precheck: { ack_required: false, code: null, db_kind: "sqlite", problem: null },
			rollback: { mode: "none", reason: null, to_version: null, db_window_ends_at: null },
			self_update: { available: false, code: "package", message: "Installed from a package; update it with the package manager." },
		});
		this.get(/^\/updates\/woven-auto-rollout$/, {
			enabled: false,
			source: "server",
			version: "1.0.0",
			batch_size: 5,
			settle_delay_secs: 1800,
			preview: [],
			rollout: null,
		});
		this.get(/^\/updates\/woven-bundle$/, {
			status: "ok",
			source: "server",
			version: "1.0.0",
			expected_version: "1.0.0",
			artifacts: [],
			warnings: [],
			location: null,
			reason: null,
			fallback_reason: null,
			fallback_hosts: 0,
			release_fallback: false,
			verified_at: AT,
		});
	}

	private account(): void {
		this.get(/^\/setup$/, { required: false });
		this.get(/^\/auth\/providers$/, { providers: [], registration_enabled: false, sso_only: false });
		this.get(/^\/me\/mfa$/, { enabled: false, enabled_at: null, pending: false, recovery_codes_left: 0 });
		this.get(/^\/me\/tokens$/, []);
		this.get(/^\/me\/identities$/, []);
		this.get(/^\/me\/sessions$/, [
			{ id: "s1", current: true, ip: "192.0.2.10", user_agent: "Firefox on Linux", created_at: AT, last_seen_at: AT, absolute_expiry: AT },
		]);
		this.get(/^\/me\/notification-preferences$/, {
			email_ready: true,
			email_verified: true,
			events: [{ id: "server_crashed", label: "Server crashed", email: false }],
		});
		this.get(/^\/me\/notification-channels$/, []);
	}

	private server(): void {
		const metrics = (memoryKey: string) => ({
			range: "1h",
			step_secs: 60,
			network_available: true,
			points: Array.from({ length: 30 }, (_, i) => ({
				at: new Date(Date.parse(AT) + i * 60_000).toISOString(),
				cpu_percent: 20 + 10 * Math.sin(i / 3),
				[memoryKey]: 2e9 + i * 2e7,
				net_rx_bytes_per_sec: 20000 + i * 900,
				net_tx_bytes_per_sec: 8000 + i * 400,
				players: 3,
			})),
		});
		this.get(/^\/hosts\/[^/]+\/metrics$/, metrics("memory_used_bytes"));
		this.get(/^\/servers\/[^/]+\/metrics$/, metrics("memory_bytes"));
	}
}
