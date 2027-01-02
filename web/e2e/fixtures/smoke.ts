import { createHmac, randomUUID } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createServer, type Server, type Socket } from "node:net";
import { dirname, join } from "node:path";
import { type APIRequestContext, type Browser, type BrowserContext, expect, type Page, request as playwrightRequest } from "@playwright/test";

const URL_BASE = process.env.GW_SMOKE_URL ?? "http://127.0.0.1:18080";
const DATA_DIR = process.env.GW_SMOKE_DATA_DIR;

export const ADMIN_USERNAME = "smoke-admin";
export const ADMIN_EMAIL = "smoke-admin@example.test";

/** The admin password of this run: generated once, kept next to the data directory so every spec file signs in as the same account. */
export function adminPassword(): string {
	if (!DATA_DIR) {
		throw new Error("GW_SMOKE_DATA_DIR must point at the server data directory; run `bash scripts/ci/e2e-smoke.sh`");
	}
	const file = join(dirname(DATA_DIR), "smoke-admin-password");
	if (!existsSync(file)) {
		writeFileSync(file, `${randomUUID()}-${randomUUID()}`, { flag: "wx" });
	}
	return readFileSync(file, "utf8").trim();
}

export function setupToken(): string {
	if (!DATA_DIR) {
		throw new Error("GW_SMOKE_DATA_DIR must point at the server data directory; run `bash scripts/ci/e2e-smoke.sh`");
	}
	return readFileSync(join(DATA_DIR, "setup-token"), "utf8").trim();
}

export interface ApiReply<T = unknown> {
	status: number;
	body: T;
}

/** A signed-in client of the real API: cookies persist, mutating calls carry the CSRF header and the server's own origin. */
export class SmokeApi {
	private constructor(private readonly context: APIRequestContext) {}

	public static async anonymous(extraHeaders: Record<string, string> = {}): Promise<SmokeApi> {
		const context = await playwrightRequest.newContext({
			baseURL: URL_BASE,
			extraHTTPHeaders: { "x-gw-csrf": "1", origin: URL_BASE, ...extraHeaders },
		});
		return new SmokeApi(context);
	}

	/** Signs in; resolves to the sign-in answer so tests can look at `mfa_required`. */
	public static async signIn(username: string, password: string): Promise<SmokeApi> {
		const api = await SmokeApi.anonymous();
		// Sign-ins are limited per address (a burst of five, then one every twelve seconds), so a busy run waits its turn
		let status = 0;
		await expect
			.poll(
				async () => {
					status = (await api.call("POST", "/api/v1/auth/login", { username, password })).status;
					return status;
				},
				{ message: `sign in as ${username}`, timeout: 90_000, intervals: [1_000, 4_000, 8_000] },
			)
			.not.toBe(429);
		expect(status, `sign in as ${username}`).toBe(200);
		return api;
	}

	/** The first-run admin: creates it while setup is open, signs in otherwise. */
	public static async admin(): Promise<SmokeApi> {
		const anonymous = await SmokeApi.anonymous();
		const status = await anonymous.call<{ required: boolean }>("GET", "/api/v1/setup");
		if (status.body.required) {
			const created = await anonymous.call("POST", "/api/v1/setup", {
				token: setupToken(),
				username: ADMIN_USERNAME,
				email: ADMIN_EMAIL,
				password: adminPassword(),
			});
			expect(created.status).toBe(201);
			return anonymous;
		}
		await anonymous.dispose();
		return SmokeApi.signIn(ADMIN_USERNAME, adminPassword());
	}

	public async call<T = unknown>(method: string, path: string, body?: unknown): Promise<ApiReply<T>> {
		const response = await this.context.fetch(path, {
			method,
			...(body === undefined ? {} : { data: body, headers: { "content-type": "application/json" } }),
		});
		const text = await response.text();
		let parsed: unknown = text;
		try {
			parsed = text === "" ? null : JSON.parse(text);
		} catch {
			// not JSON: keep the text
		}
		return { status: response.status(), body: parsed as T };
	}

	/** A multipart POST of one file after the text fields. */
	public async upload(path: string, fields: Record<string, string>, file: { name: string; buffer: Buffer }): Promise<ApiReply> {
		const response = await this.context.post(path, {
			multipart: { ...fields, file: { name: file.name, mimeType: "application/octet-stream", buffer: file.buffer } },
		});
		const text = await response.text();
		let parsed: unknown = text;
		try {
			parsed = JSON.parse(text);
		} catch {
			// not JSON
		}
		return { status: response.status(), body: parsed };
	}

	/** A browser context that holds this client's session, so a page starts signed in without spending another sign-in attempt. */
	public async browserContext(browser: Browser): Promise<BrowserContext> {
		return browser.newContext({ storageState: await this.context.storageState() });
	}

	public async dispose(): Promise<void> {
		await this.context.dispose();
	}
}

/** Signs a browser page in through the form, as a person does. */
export async function signInPage(page: Page, username: string, password: string): Promise<void> {
	await page.goto("/login");
	await page.getByLabel("Username").fill(username);
	await page.getByLabel("Password", { exact: true }).fill(password);
	await page.getByRole("button", { name: "Sign in" }).click();
	await expect(page).not.toHaveURL(/\/login/);
}

//#region TOTP

const BASE32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

function base32Decode(text: string): Buffer {
	let bits = 0;
	let value = 0;
	const out: number[] = [];
	for (const char of text.replace(/[=\s]/g, "").toUpperCase()) {
		value = (value << 5) | BASE32.indexOf(char);
		bits += 5;
		if (bits >= 8) {
			out.push((value >>> (bits - 8)) & 0xff);
			bits -= 8;
		}
	}
	return Buffer.from(out);
}

/** The six digit code of an authenticator secret at `time` (RFC 6238, SHA-1, 30 seconds). */
export function totp(secret: string, time = Date.now()): string {
	const counter = Buffer.alloc(8);
	counter.writeBigUInt64BE(BigInt(Math.floor(time / 1000 / 30)));
	const digest = createHmac("sha1", base32Decode(secret)).update(counter).digest();
	const offset = (digest[digest.length - 1] ?? 0) & 0xf;
	const code = (digest.readUInt32BE(offset) & 0x7fffffff) % 1_000_000;
	return String(code).padStart(6, "0");
}

//#endregion

//#region SMTP stub

export interface StubMessage {
	to: string[];
	body: string;
}

/** A plain SMTP listener on loopback that accepts every message and keeps it, so invitation links can be read back. */
export class SmtpStub {
	public readonly messages: StubMessage[] = [];
	private server: Server | null = null;
	private port = 0;

	public async start(): Promise<number> {
		this.server = createServer((socket) => this.session(socket));
		await new Promise<void>((resolve) => this.server?.listen(0, "127.0.0.1", resolve));
		const address = this.server.address();
		this.port = typeof address === "object" && address ? address.port : 0;
		return this.port;
	}

	public async stop(): Promise<void> {
		await new Promise<void>((resolve) => (this.server ? this.server.close(() => resolve()) : resolve()));
	}

	private session(socket: Socket): void {
		let buffer = "";
		let inData = false;
		let message: StubMessage = { to: [], body: "" };
		socket.write("220 stub ESMTP\r\n");
		socket.on("data", (chunk) => {
			buffer += chunk.toString("utf8");
			for (;;) {
				if (inData) {
					const end = buffer.indexOf("\r\n.\r\n");
					if (end < 0) {
						return;
					}
					message.body = buffer.slice(0, end);
					buffer = buffer.slice(end + 5);
					inData = false;
					this.messages.push(message);
					message = { to: [], body: "" };
					socket.write("250 queued\r\n");
					continue;
				}
				const newline = buffer.indexOf("\r\n");
				if (newline < 0) {
					return;
				}
				const line = buffer.slice(0, newline);
				buffer = buffer.slice(newline + 2);
				const verb = line.slice(0, 4).toUpperCase();
				if (verb === "EHLO" || verb === "HELO") {
					socket.write("250-stub\r\n250 SIZE 10485760\r\n");
				} else if (verb === "RCPT") {
					message.to.push(line.replace(/^rcpt to:\s*<?/i, "").replace(/>.*$/, ""));
					socket.write("250 ok\r\n");
				} else if (verb === "DATA") {
					inData = true;
					socket.write("354 go\r\n");
				} else if (verb === "QUIT") {
					socket.end("221 bye\r\n");
				} else {
					socket.write("250 ok\r\n");
				}
			}
		});
		socket.on("error", () => undefined);
	}

	/** The one-time token in the newest message to `address`, found in a link such as `/accept-invitation#token=...`. */
	public tokenFor(address: string, path: string): string | null {
		for (const message of [...this.messages].reverse()) {
			if (!message.to.some((to) => to.toLowerCase() === address.toLowerCase())) {
				continue;
			}
			const text = message.body.replace(/=\r\n/g, "").replace(/=3D/gi, "=");
			const found = text.match(new RegExp(`${path}#token=([A-Za-z0-9_-]+)`));
			if (found?.[1]) {
				return found[1];
			}
		}
		return null;
	}
}

/** Points the server at the stub and proves the settings with a test message, so invitations work. */
export async function verifySmtp(admin: SmokeApi, port: number): Promise<void> {
	const saved = await admin.call("PATCH", "/api/v1/settings", {
		"smtp.host": "127.0.0.1",
		"smtp.port": port,
		"smtp.tls_mode": "insecure_plain",
		"smtp.from_address": "gameweaver@example.test",
	});
	expect(saved.status, JSON.stringify(saved.body)).toBe(200);
	const sent = await admin.call("POST", "/api/v1/admin/smtp/test", { to: ADMIN_EMAIL });
	expect(sent.status, JSON.stringify(sent.body)).toBe(200);
}

//#endregion

//#region Users

export interface Person {
	id: string;
	username: string;
	email: string;
	password: string;
}

interface RoleRef {
	id: string;
	name: string;
}

/** The id of a built-in role by name. */
export async function roleId(admin: SmokeApi, name: string): Promise<string> {
	const roles = await admin.call<RoleRef[]>("GET", "/api/v1/roles");
	const found = roles.body.find((role) => role.name === name);
	if (!found) {
		throw new Error(`no role named ${name}`);
	}
	return found.id;
}

/** Invites an address and accepts the invitation from the stub's mailbox, the way a person would; resolves to the new account. */
export async function createPerson(admin: SmokeApi, stub: SmtpStub, username: string, roles: string[]): Promise<Person> {
	const email = `${username}@example.test`;
	const password = `${randomUUID()}-${randomUUID()}`;
	const invited = await admin.call("POST", "/api/v1/invitations", { email, roles });
	expect(invited.status, JSON.stringify(invited.body)).toBe(201);
	let token: string | null = null;
	await expect
		.poll(
			() => {
				token = stub.tokenFor(email, "/accept-invitation");
				return token;
			},
			{ timeout: 20_000 },
		)
		.not.toBeNull();
	const anonymous = await SmokeApi.anonymous();
	const accepted = await anonymous.call("POST", "/api/v1/invitations/accept", { token, username, password });
	expect(accepted.status, JSON.stringify(accepted.body)).toBe(201);
	await anonymous.dispose();
	const listing = await admin.call<{ items: Array<{ id: string; username: string }> }>("GET", `/api/v1/users?q=${username}`);
	const id = listing.body.items.find((user) => user.username === username)?.id;
	if (!id) {
		throw new Error(`user ${username} was not created`);
	}
	return { id, username, email, password };
}

//#endregion
