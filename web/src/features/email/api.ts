import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type SmtpStatus = components["schemas"]["SmtpStatus"];
export type TlsMode = components["schemas"]["TlsMode"];
export type ValidateResponse = components["schemas"]["ValidateResponse"];
export type TestResponse = components["schemas"]["TestResponse"];
export type StageResult = components["schemas"]["StageResult"];

/** The editable SMTP settings as the form holds them; the password is never read back, only whether one is stored. */
export interface SmtpValues {
	host: string;
	port: string;
	tls_mode: TlsMode;
	username: string;
	from_address: string;
	from_name: string;
	ca_certificate: string;
	trust_all_certificates: boolean;
}

/** The loaded settings: form values plus facts the form needs for hints and read-only fields. */
export interface SmtpSettings {
	values: SmtpValues;
	passwordSet: boolean;
	/** Keys that cannot be edited here because an environment variable forces them or the caller may not change them. */
	locked: ReadonlySet<string>;
}

const PREFIX = "smtp.";
const TLS_MODES: readonly TlsMode[] = ["implicit", "starttls", "insecure_plain"];

function text(value: unknown): string {
	return typeof value === "string" ? value : "";
}

/** Calls behind the SMTP form: read and save the `smtp.*` settings, check the connection and send a test message. */
export class SmtpApi {
	public async load(): Promise<SmtpSettings> {
		const listing = unwrap(await api.GET("/api/v1/settings"));
		const entries = listing.groups.flatMap((group) => group.settings).filter((entry) => entry.key.startsWith(PREFIX));
		const byKey = new Map(entries.map((entry) => [entry.key, entry]));
		const value = (key: string): unknown => byKey.get(`${PREFIX}${key}`)?.value;
		const mode = text(value("tls_mode"));
		const locked = new Set(entries.filter((entry) => entry.read_only || entry.forced_by).map((entry) => entry.key.slice(PREFIX.length)));
		return {
			values: {
				host: text(value("host")),
				port: String(value("port") ?? "587"),
				tls_mode: TLS_MODES.find((candidate) => candidate === mode) ?? "starttls",
				username: text(value("username")),
				from_address: text(value("from_address")),
				from_name: text(value("from_name")),
				ca_certificate: text(value("ca_certificate")),
				trust_all_certificates: value("trust_all_certificates") === true,
			},
			passwordSet: text(value("password")) !== "",
			locked,
		};
	}

	/** Saves the given `smtp.*` values; the keys are the part after `smtp.`. */
	public async save(changes: Record<string, string | number | boolean>): Promise<void> {
		const body = Object.fromEntries(Object.entries(changes).map(([key, value]) => [`${PREFIX}${key}`, value]));
		// The schema only says "object", which the generator renders as a map to undefined
		unwrap(await api.PATCH("/api/v1/settings", { body: body as unknown as Record<string, undefined> }));
	}

	/** Checks the form's values without saving them; `password` is left out to reuse the stored one. */
	public async validate(values: SmtpValues, password: string): Promise<ValidateResponse> {
		const port = Number.parseInt(values.port, 10);
		return unwrap(
			await api.POST("/api/v1/admin/smtp/validate", {
				body: {
					host: values.host.trim(),
					...(Number.isInteger(port) ? { port } : {}),
					tls_mode: values.tls_mode,
					username: values.username.trim(),
					from_address: values.from_address.trim(),
					from_name: values.from_name.trim(),
					ca_certificate: values.ca_certificate,
					trust_all_certificates: values.trust_all_certificates,
					...(password !== "" ? { password } : {}),
				},
			}),
		);
	}

	/** Sends the test message with the saved settings. */
	public async sendTest(to: string): Promise<TestResponse> {
		return unwrap(await api.POST("/api/v1/admin/smtp/test", { body: { to: to.trim() } }));
	}
}

export const smtpApi = new SmtpApi();

const STAGE_LABELS: Record<StageResult["stage"], string> = {
	config: "Settings",
	dns: "DNS lookup",
	connect: "Connection",
	tls: "Encryption (TLS)",
	auth: "Sign-in",
};

export function stageLabel(stage: StageResult["stage"]): string {
	return STAGE_LABELS[stage];
}
