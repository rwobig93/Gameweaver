import { api, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/gen/schema";

export type SettingEntry = components["schemas"]["Listing"]["groups"][number]["settings"][number];
export type SettingsListing = components["schemas"]["Listing"];
export type ProviderView = components["schemas"]["ProviderView"];
export type ProviderInput = components["schemas"]["ProviderInput"];
export type ProviderKind = components["schemas"]["ProviderKind"];
export type RoleMapping = components["schemas"]["RoleMapping"];
export type RoleView = components["schemas"]["RoleView"];
export type SmtpStatusView = components["schemas"]["StatusResponse"];
export type OutboxEntry = components["schemas"]["OutboxEntry"];

/** What a setting accepts, read from the listing; the generated union is narrowed by `type`. */
export type SettingKind =
	| { type: "bool" }
	| { type: "int"; min: number; max: number }
	| { type: "string"; max_len: number }
	| { type: "enum"; values: string[] }
	| { type: "duration"; min_secs: number; max_secs: number }
	| { type: "time_of_day" }
	| { type: "list"; max_items: number; item_max_len: number }
	| { type: "json"; max_len: number };

export function kindOf(entry: SettingEntry): SettingKind {
	return entry.kind as unknown as SettingKind;
}

/** A refused change: the message plus the reason per key, when the server names them. */
export class SettingsRejected extends ApiError {
	public readonly errors: Readonly<Record<string, string>>;

	public constructor(base: ApiError, errors: Record<string, string>) {
		super(base.status, base.code, base.message, base.requestId);
		this.errors = errors;
	}
}

function keyErrors(error: unknown): Record<string, string> {
	const raw = (error as { errors?: unknown } | null)?.errors;
	if (typeof raw !== "object" || raw === null) {
		return {};
	}
	return Object.fromEntries(Object.entries(raw).filter((pair): pair is [string, string] => typeof pair[1] === "string"));
}

/** Calls behind the admin settings, email and sign-in provider pages. */
export class AdminSettingsApi {
	public async list(): Promise<SettingsListing> {
		return unwrap(await api.GET("/api/v1/settings"));
	}

	/** Saves all changes atomically; `null` restores a default. Throws `SettingsRejected` with the reason per key. */
	public async save(changes: Record<string, unknown>): Promise<void> {
		// The schema only says "object", which the generator renders as a map to undefined
		const result = await api.PATCH("/api/v1/settings", { body: changes as unknown as Record<string, undefined> });
		if (!result.response.ok) {
			throw new SettingsRejected(ApiError.fromResult(result.error, result.response), keyErrors(result.error));
		}
	}

	public async smtpStatus(): Promise<SmtpStatusView> {
		return unwrap(await api.GET("/api/v1/admin/smtp/status"));
	}

	public async failedOutbox(): Promise<OutboxEntry[]> {
		return unwrap(await api.GET("/api/v1/admin/smtp/outbox", { params: { query: { status: "failed", limit: 20 } } }));
	}

	public async providers(): Promise<ProviderView[]> {
		return unwrap(await api.GET("/api/v1/identity-providers"));
	}

	public async roles(): Promise<RoleView[]> {
		return unwrap(await api.GET("/api/v1/roles"));
	}

	public async createProvider(slug: string, kind: ProviderKind, settings: ProviderInput): Promise<ProviderView> {
		return unwrap(await api.POST("/api/v1/identity-providers", { body: { slug, kind, ...settings } }));
	}

	public async updateProvider(id: string, version: number, settings: ProviderInput): Promise<ProviderView> {
		return unwrap(await api.PUT("/api/v1/identity-providers/{id}", { params: { path: { id } }, body: { version, ...settings } }));
	}

	public async deleteProvider(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/identity-providers/{id}", { params: { path: { id } } }));
	}
}

export const adminSettingsApi = new AdminSettingsApi();
