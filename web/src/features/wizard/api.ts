import { allGames } from "@/lib/api/allGames";
import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type GameView = components["schemas"]["GameView"];
export type ProfileSummary = components["schemas"]["ProfileSummary"];
export type CreateAccepted = components["schemas"]["CreateAccepted"];
export type CreateBody = components["schemas"]["CreateServer"];
export type PortRole = keyof components["schemas"]["PortsView"];
export type SettingName = "max_players" | "memory_min_mb" | "memory_max_mb";
export type HostOption = components["schemas"]["HostOption"];
export type PortOption = Omit<components["schemas"]["PortOption"], "role"> & { role: PortRole };
export type PortPreviewData = Omit<components["schemas"]["PortPreview"], "ports"> & { ports: PortOption[] };
export type SettingOption = Omit<components["schemas"]["SettingOption"], "name"> & { name: SettingName };
export type PasswordName = "password" | "admin_password" | "rcon_password" | "game_token";
export type PasswordOption = Omit<components["schemas"]["PasswordOption"], "kind"> & { kind: PasswordName };
export type VariableOption = components["schemas"]["VariableOption"];
export type CreateOptions = Omit<components["schemas"]["CreateOptions"], "ports" | "settings" | "passwords"> & {
	ports: PortPreviewData | null;
	settings: SettingOption[];
	passwords: PasswordOption[];
};

const PORT_ROLES: readonly string[] = ["game", "peer", "query", "rcon"];
const SETTING_NAMES: readonly string[] = ["max_players", "memory_min_mb", "memory_max_mb"];
const PASSWORD_NAMES: readonly string[] = ["password", "admin_password", "rcon_password", "game_token"];

/** Keeps the ports, settings and passwords this UI has a field for; the schema types their names as plain strings. */
export function narrowOptions(options: components["schemas"]["CreateOptions"]): CreateOptions {
	const ports = options.ports ? { ...options.ports, ports: options.ports.ports.filter((port): port is PortOption => PORT_ROLES.includes(port.role)) } : null;
	return {
		...options,
		ports,
		settings: options.settings.filter((setting): setting is SettingOption => SETTING_NAMES.includes(setting.name)),
		passwords: options.passwords.filter((password): password is PasswordOption => PASSWORD_NAMES.includes(password.kind)),
	};
}

/** Calls behind the create-server wizard. */
export class WizardApi {
	public async games(): Promise<GameView[]> {
		return allGames();
	}

	/** Shared profiles of `gameId` the caller can see. */
	public async sharedProfiles(gameId: string): Promise<ProfileSummary[]> {
		const query = { per_page: 200, "filter[game_id]": gameId, "filter[kind]": "shared" };
		const page = unwrap(await api.GET("/api/v1/profiles", { params: { query: query as never } }));
		return page.items.filter((profile) => profile.game_id === gameId && profile.kind === "shared");
	}

	/** With a shared profile the answer leaves out the values that the profile sets. */
	public async options(gameId: string, hostId: string | null, sharedProfileId: string | null): Promise<CreateOptions> {
		const query = {
			game_id: gameId,
			...(hostId ? { host_id: hostId } : {}),
			...(sharedProfileId ? { shared_profile_id: sharedProfileId } : {}),
		};
		return narrowOptions(unwrap(await api.GET("/api/v1/servers/create-options", { params: { query } })));
	}

	/** Creates the server; a repeat with the same key answers with the first result. */
	public async create(body: CreateBody, idempotencyKey: string): Promise<CreateAccepted> {
		return unwrap(
			await api.POST("/api/v1/servers", {
				params: { header: { "Idempotency-Key": idempotencyKey } },
				body,
			}),
		);
	}

	/** Moves a new server to the chosen ports. */
	public async setPorts(serverId: string, version: number, ports: Partial<Record<PortRole, number>>): Promise<void> {
		unwrap(await api.PATCH("/api/v1/servers/{id}/ports", { params: { path: { id: serverId } }, body: { ports, expected_version: version } }));
	}

	public async start(serverId: string): Promise<void> {
		unwrap(await api.POST("/api/v1/servers/{id}/start", { params: { path: { id: serverId } } }));
	}
}

export const wizardApi = new WizardApi();
