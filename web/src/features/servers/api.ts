import { type ListSearch, toListQuery } from "@/components/data";
import type { Resolved } from "@/features/profiles/definition";
import { api, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/gen/schema";

type Schemas = components["schemas"];

export type Server = Schemas["ServerView"];
export type ServerList = Schemas["ListPage_ServerView"];
export type Activity = Schemas["ActivityView"];
export type ActivityList = Schemas["ListPage_ActivityView"];
export type Grant = Schemas["GrantView"];
export type Game = Schemas["GameView"];
export type PortRole = keyof Schemas["PortsView"];
/** The passwords and the token of a server, as the API names them. */
export type SecretKind = "password" | "admin_password" | "rcon_password" | "game_token";
export type PortReport = Schemas["PortReport"];
export type Reachability = Schemas["Reachability"];
export type Backup = Schemas["BackupView"];
export type BackupSettings = Schemas["SettingsView"];
export type FileEntry = Schemas["EntryView"];
export type FileListing = Schemas["ListingView"];
export type FileContent = Schemas["ContentView"];
export type ModItem = Schemas["ModView"];
export type Role = Schemas["RoleView"];
export type PermissionSummary = Schemas["PermissionSummary"];

/** The generated `resolved` is an opaque object; the profile editor's `Resolved` describes it. */
export type EffectiveConfig = Omit<Schemas["EffectiveConfigView"], "resolved"> & { resolved: Resolved };

/** The change a PATCH of a server accepts; `null` clears a limit. The generated `override` is an opaque object, so any document is accepted here. */
export type ServerChanges = Omit<Schemas["PatchServer"], "expected_version" | "override"> & { override?: unknown };

export type LifecycleAction = "start" | "stop" | "restart" | "kill";

const CSRF_HEADER = "x-gw-csrf";
const PAGE_SIZE = 200;
const ACTIVITY_PAGE = 50;

function idPath(id: string): { params: { path: { id: string } } } {
	return { params: { path: { id } } };
}

/** A 202 answer means the host was still working when the server stopped waiting; the work continues as an activity. */
function settled<T>(result: { data?: T; error?: unknown; response: Response }): Exclude<T, Schemas["PendingView"]> {
	const data = unwrap(result);
	if (result.response.status === 202) {
		throw new ApiError(202, "host_pending", "The host is still working on this; try again in a moment", result.response.headers.get("x-request-id") ?? "");
	}
	return data as Exclude<T, Schemas["PendingView"]>;
}

/** Calls behind the server pages: list, detail, lifecycle, settings, ports, activity and grants. */
export class ServersApi {
	public async list(search: ListSearch): Promise<ServerList> {
		return unwrap(await api.GET("/api/v1/servers", { params: { query: toListQuery(search) as never } }));
	}

	public async get(id: string): Promise<Server> {
		return unwrap(await api.GET("/api/v1/servers/{id}", idPath(id)));
	}

	/** Saves against the version that was read; a stale version answers 412 `version_conflict`. */
	public async patch(server: Pick<Server, "id" | "version">, changes: ServerChanges): Promise<Server> {
		const body = { ...changes, expected_version: server.version } as Schemas["PatchServer"];
		return unwrap(await api.PATCH("/api/v1/servers/{id}", { ...idPath(server.id), body }));
	}

	public async act(id: string, action: LifecycleAction): Promise<void> {
		const params = idPath(id);
		switch (action) {
			case "start":
				unwrap(await api.POST("/api/v1/servers/{id}/start", params));
				break;
			case "stop":
				unwrap(await api.POST("/api/v1/servers/{id}/stop", params));
				break;
			case "restart":
				unwrap(await api.POST("/api/v1/servers/{id}/restart", params));
				break;
			case "kill":
				unwrap(await api.POST("/api/v1/servers/{id}/kill", params));
				break;
		}
	}

	public async install(id: string): Promise<void> {
		unwrap(await api.POST("/api/v1/servers/{id}/install", idPath(id)));
	}

	public async update(id: string, validate: boolean): Promise<void> {
		unwrap(await api.POST("/api/v1/servers/{id}/update", { params: { path: { id }, query: { validate } } }));
	}

	public async rollback(id: string): Promise<void> {
		unwrap(await api.POST("/api/v1/servers/{id}/rollback", idPath(id)));
	}

	public async remove(id: string, deleteBackups: boolean): Promise<void> {
		unwrap(await api.DELETE("/api/v1/servers/{id}", { params: { path: { id }, query: { delete_backups: deleteBackups } } }));
	}

	public async setFavorite(id: string, favorite: boolean): Promise<void> {
		unwrap(favorite ? await api.POST("/api/v1/servers/{id}/favorite", idPath(id)) : await api.DELETE("/api/v1/servers/{id}/favorite", idPath(id)));
	}

	public async transferOwner(id: string, userId: string): Promise<void> {
		unwrap(await api.POST("/api/v1/servers/{id}/owner", { ...idPath(id), body: { user_id: userId } }));
	}

	/** What the caller may do on this server, so only working controls are rendered. */
	public async permissions(id: string): Promise<PermissionSummary> {
		return unwrap(await api.GET("/api/v1/servers/{id}/permissions", idPath(id)));
	}

	public async effectiveConfig(id: string): Promise<EffectiveConfig> {
		return unwrap(await api.GET("/api/v1/servers/{id}/effective-config", idPath(id))) as EffectiveConfig;
	}

	/** The override overlay of a server, which is a profile of its own. */
	public async overrideDocument(profileId: string): Promise<unknown> {
		return unwrap(await api.GET("/api/v1/profiles/{id}", idPath(profileId))).definition;
	}

	public async game(id: string): Promise<Game> {
		return unwrap(await api.GET("/api/v1/games/{id}", idPath(id)));
	}

	public async reachability(id: string): Promise<Reachability> {
		return unwrap(await api.POST("/api/v1/servers/{id}/reachability", idPath(id)));
	}

	public async setPorts(server: Pick<Server, "id" | "version">, ports: Partial<Record<PortRole, number>>): Promise<Server> {
		return unwrap(await api.PATCH("/api/v1/servers/{id}/ports", { ...idPath(server.id), body: { ports, expected_version: server.version } }));
	}

	/** Servers of a host, one page, for the bulk actions and the host column. */
	public async all(): Promise<Server[]> {
		return unwrap(await api.GET("/api/v1/servers", { params: { query: { sort: "name", dir: "asc", per_page: PAGE_SIZE } } })).items;
	}

	public async activity(id: string): Promise<ActivityList> {
		const query = { "filter[server_id]": id, sort: "created_at", dir: "desc", per_page: ACTIVITY_PAGE };
		return unwrap(await api.GET("/api/v1/activity", { params: { query: query as never } }));
	}

	/** Relays a Steam Guard code to an install or update that waits for one. */
	public async sendSteamGuardCode(activityId: string, code: string): Promise<void> {
		unwrap(await api.POST("/api/v1/activity/{id}/steam-guard", { ...idPath(activityId), body: { code } }));
	}

	public async cancelActivity(activityId: string): Promise<void> {
		unwrap(await api.POST("/api/v1/activity/{id}/cancel", idPath(activityId)));
	}

	public async grants(id: string): Promise<Grant[]> {
		return unwrap(await api.GET("/api/v1/grants", { params: { query: { scope_type: "server", scope_id: id } } }));
	}

	public async addGrant(id: string, principalType: "user" | "role", principalId: string, permission: string): Promise<void> {
		const body = { scope_type: "server", scope_id: id, principal_type: principalType, principal_id: principalId, permission };
		unwrap(await api.POST("/api/v1/grants", { body }));
	}

	public async removeGrant(grantId: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/grants/{id}", idPath(grantId)));
	}

	/** Sets (or with `null` clears) a password; the value is sealed and never returned. */
	public async setSecret(id: string, kind: SecretKind, value: string | null): Promise<void> {
		unwrap(await api.PUT("/api/v1/servers/{id}/secrets/{kind}", { params: { path: { id, kind } }, body: { value } }));
	}

	/** Lets the server make a password up. */
	public async generateSecret(id: string, kind: SecretKind): Promise<void> {
		unwrap(await api.PUT("/api/v1/servers/{id}/secrets/{kind}", { params: { path: { id, kind } }, body: { value: null, generate: true } }));
	}

	/** The value of a password the server made up; others are never returned. */
	public async revealSecret(id: string, kind: SecretKind): Promise<string> {
		return unwrap(await api.POST("/api/v1/servers/{id}/secrets/{kind}/reveal", { params: { path: { id, kind } } })).value;
	}

	public async roles(): Promise<Role[]> {
		return unwrap(await api.GET("/api/v1/roles"));
	}
}

/** Calls behind the Backups tab. */
export class BackupsApi {
	public async list(id: string): Promise<Backup[]> {
		return unwrap(await api.GET("/api/v1/servers/{id}/backups", idPath(id))).items;
	}

	public async create(id: string, note: string): Promise<Backup> {
		return unwrap(await api.POST("/api/v1/servers/{id}/backups", { ...idPath(id), body: { note } }));
	}

	public async settings(id: string): Promise<BackupSettings> {
		return unwrap(await api.GET("/api/v1/servers/{id}/backup-settings", idPath(id)));
	}

	public async saveSettings(id: string, body: { cron: string | null; keep_last: number; pre_update: boolean }): Promise<BackupSettings> {
		return unwrap(await api.PUT("/api/v1/servers/{id}/backup-settings", { ...idPath(id), body }));
	}

	public async restore(backupId: string, targetServerId: string): Promise<void> {
		unwrap(await api.POST("/api/v1/backups/{id}/restore", { ...idPath(backupId), body: { target_server_id: targetServerId } }));
	}

	public async remove(backupId: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/backups/{id}", idPath(backupId)));
	}

	/** Same-origin URL that downloads the archive as an attachment. */
	public downloadUrl(backupId: string): string {
		return `/api/v1/backups/${encodeURIComponent(backupId)}/download`;
	}
}

/** Calls behind the Mods tab. */
export class ModsApi {
	public async list(id: string): Promise<ModItem[]> {
		return unwrap(await api.GET("/api/v1/servers/{id}/mods", idPath(id))).mods;
	}

	public async installWorkshop(id: string, workshop: string): Promise<void> {
		unwrap(await api.POST("/api/v1/servers/{id}/mods", { ...idPath(id), body: { workshop } }));
	}

	public async updateAll(id: string): Promise<number> {
		return unwrap(await api.POST("/api/v1/servers/{id}/mods/update", idPath(id))).activity_ids.length;
	}

	public async patch(id: string, modId: string, changes: { enabled?: boolean; load_order?: number }): Promise<void> {
		unwrap(await api.PATCH("/api/v1/servers/{id}/mods/{mod_id}", { params: { path: { id, mod_id: modId } }, body: changes }));
	}

	public async uninstall(id: string, modId: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/servers/{id}/mods/{mod_id}", { params: { path: { id, mod_id: modId } } }));
	}
}

/** Calls behind the Files tab. */
export class FilesApi {
	public async list(id: string, path: string): Promise<FileListing> {
		return settled(await api.GET("/api/v1/servers/{id}/files", { params: { path: { id }, query: { path } } }));
	}

	public async read(id: string, path: string): Promise<FileContent> {
		return settled(await api.GET("/api/v1/servers/{id}/files/content", { params: { path: { id }, query: { path } } }));
	}

	/** Saves against the modification time that was read; a changed file answers 409 `stale_file`. */
	public async write(id: string, path: string, content: string, expectedModifiedAt: number): Promise<{ modified_at: number }> {
		const query = { path, expected_modified_at: expectedModifiedAt };
		return settled(await api.PUT("/api/v1/servers/{id}/files/content", { params: { path: { id }, query }, body: { content } }));
	}

	public async remove(id: string, path: string, recursive: boolean): Promise<void> {
		unwrap(await api.DELETE("/api/v1/servers/{id}/files", { params: { path: { id }, query: { path, recursive } } }));
	}

	public async rename(id: string, from: string, to: string): Promise<void> {
		unwrap(await api.POST("/api/v1/servers/{id}/files/rename", { ...idPath(id), body: { from, to } }));
	}

	public async mkdir(id: string, path: string): Promise<void> {
		unwrap(await api.POST("/api/v1/servers/{id}/files/mkdir", { ...idPath(id), body: { path } }));
	}

	public async repairPermissions(id: string): Promise<{ fixed: number; failed: number }> {
		return settled(await api.POST("/api/v1/servers/{id}/files/repair-permissions", idPath(id)));
	}

	private async token(id: string, path: string, direction: "download" | "upload"): Promise<string> {
		return unwrap(await api.POST("/api/v1/servers/{id}/files/transfers", { ...idPath(id), body: { path, direction } })).token;
	}

	/** Single-use same-origin URL that downloads a file; the token is valid for 60 seconds. */
	public async downloadUrl(id: string, path: string): Promise<string> {
		const token = await this.token(id, path, "download");
		return `/api/v1/servers/${encodeURIComponent(id)}/files/download?path=${encodeURIComponent(path)}&token=${encodeURIComponent(token)}`;
	}

	/** Uploads one file as multipart form data; `fetch` cannot report upload progress, so this uses `XMLHttpRequest`. */
	public async upload(id: string, path: string, file: File, overwrite: boolean, onProgress: (fraction: number) => void): Promise<void> {
		const token = await this.token(id, path, "upload");
		const query = `path=${encodeURIComponent(path)}&token=${encodeURIComponent(token)}&overwrite=${overwrite ? "true" : "false"}`;
		await new Promise<void>((resolve, reject) => {
			const form = new FormData();
			form.append("file", file, file.name);
			const request = new XMLHttpRequest();
			request.open("POST", `/api/v1/servers/${encodeURIComponent(id)}/files/upload?${query}`);
			request.withCredentials = true;
			request.setRequestHeader(CSRF_HEADER, "1");
			request.upload.onprogress = (event) => {
				if (event.lengthComputable && event.total > 0) {
					onProgress(event.loaded / event.total);
				}
			};
			request.onerror = () => reject(new ApiError(0, "network", "The upload could not reach the server", ""));
			request.onload = () => {
				let body: unknown = null;
				try {
					body = JSON.parse(request.responseText);
				} catch {
					body = null;
				}
				const requestId = request.getResponseHeader("x-request-id") ?? "";
				if (request.status >= 200 && request.status < 300) {
					resolve();
				} else if (ApiError.isBody(body)) {
					reject(new ApiError(request.status, body.code, body.message, body.request_id || requestId));
				} else {
					reject(new ApiError(request.status, "unknown", `The server answered with HTTP ${request.status}`, requestId));
				}
			};
			request.send(form);
		});
	}
}

export const serversApi = new ServersApi();
export const backupsApi = new BackupsApi();
export const modsApi = new ModsApi();
export const filesApi = new FilesApi();
