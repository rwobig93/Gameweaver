import type { Page, Route } from "@playwright/test";
import type { components } from "../../src/lib/api/gen/schema";

type HostSummary = components["schemas"]["HostSummary"];
type HostDetail = components["schemas"]["HostDetail"];
type ServerView = components["schemas"]["ServerView"];

const NOW = "2026-12-01T10:00:00Z";

/**
 * Seeded hosts and servers. The server under test has no Woven to enroll, so the host and server
 * reads are answered here; every other call reaches the real server.
 */
export class A11yMocks {
	public readonly hostId = "00000000-0000-4000-8000-0000000000a1";
	public readonly serverId = "00000000-0000-4000-8000-0000000000b1";

	private host(): HostSummary {
		return {
			arch: "x86_64",
			created_at: NOW,
			enabled: true,
			id: this.hostId,
			install_kind: "package",
			last_seen_at: NOW,
			name: "seeded-host",
			os: "linux",
			owner_id: null,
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
			woven_version: "1.0.0",
		};
	}

	private hostDetail(): HostDetail {
		return {
			...this.host(),
			certificate_expires_at: null,
			connected_at: NOW,
			failed_versions: [],
			inventory: null,
			inventory_at: null,
			last_connection_error: null,
			metrics: null,
			port_ranges: "27000-27100",
			protocol: 1,
			warnings: [],
		};
	}

	private server(gameId: string): ServerView {
		return {
			actual_state: "running",
			admin_password_set: false,
			build_version: "1.0",
			config_revision: 1,
			created_at: NOW,
			degraded_steps: [],
			deleting: false,
			desired_state: "running",
			eula_accepted_at: null,
			eula_accepted_by: null,
			favorite: false,
			game_id: gameId,
			host_id: this.hostId,
			id: this.serverId,
			is_private: false,
			max_players: 16,
			memory_max_mb: 4096,
			memory_min_mb: 1024,
			name: "Seeded server",
			override_profile_id: this.serverId,
			owner_id: null,
			password_set: false,
			ports: { game: 27015, peer: null, query: 27016, rcon: null } as ServerView["ports"],
			rcon_password_set: false,
			shared_profile_id: null,
			state_changed_at: NOW,
			state_reason: "user",
			updated_at: NOW,
			version: 1,
		};
	}

	public async install(page: Page, gameId: string): Promise<void> {
		const json = (route: Route, body: unknown) => route.fulfill({ json: body });
		const page1 = <T>(items: T[]) => ({ items, page: 1, per_page: 200, total: items.length, next_cursor: null });
		await page.route(/\/api\/v1\/hosts(\?.*)?$/, (route) => (route.request().method() === "GET" ? json(route, page1([this.host()])) : route.fallback()));
		await page.route(new RegExp(`/api/v1/hosts/${this.hostId}$`), (route) =>
			route.request().method() === "GET" ? json(route, this.hostDetail()) : route.fallback(),
		);
		await page.route(/\/api\/v1\/servers(\?.*)?$/, (route) =>
			route.request().method() === "GET" ? json(route, page1([this.server(gameId)])) : route.fallback(),
		);
		await page.route(new RegExp(`/api/v1/servers/${this.serverId}$`), (route) =>
			route.request().method() === "GET" ? json(route, this.server(gameId)) : route.fallback(),
		);
	}
}
