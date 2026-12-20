import { ApiTransport, BuildWatcher } from "./client";
import { ApiError } from "./errors";
import { shouldRetry } from "./queryClient";

const ORIGIN = "http://localhost";

function json(status: number, body: unknown, headers: Record<string, string> = {}): Response {
	return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", ...headers } });
}

function forbidden(code: string): Response {
	return json(403, { code, message: "Not allowed", request_id: "req-1" });
}

function setup(responses: Response[]) {
	const calls: Request[] = [];
	vi.stubGlobal(
		"fetch",
		vi.fn(async (request: Request) => {
			calls.push(request);
			const next = responses.shift();
			if (!next) {
				throw new Error("unexpected request");
			}
			return next;
		}),
	);
	const watcher = new BuildWatcher("build-a");
	return { calls, watcher, transport: new ApiTransport(watcher) };
}

const post = () =>
	new Request(`${ORIGIN}/api/v1/things`, { method: "POST", body: JSON.stringify({ name: "x" }), headers: { "content-type": "application/json" } });

describe("ApiTransport", () => {
	afterEach(() => vi.unstubAllGlobals());

	it("sends a fresh request id on every request and the CSRF header on mutations only", async () => {
		const { calls, transport } = setup([json(200, {}), json(200, {}), json(200, {})]);
		await transport.fetch(new Request(`${ORIGIN}/api/v1/things`));
		await transport.fetch(post());
		await transport.fetch(post());
		const ids = calls.map((call) => call.headers.get("x-request-id"));
		expect(ids.every((id) => id && id.length > 0)).toBe(true);
		expect(new Set(ids).size).toBe(3);
		expect(calls[0]?.headers.get("x-gw-csrf")).toBeNull();
		expect(calls[1]?.headers.get("x-gw-csrf")).toBe("1");
	});

	it("prompts on mfa_stepup_required, then retries the original request once with its body", async () => {
		const { calls, transport } = setup([forbidden("mfa_stepup_required"), json(200, { ok: true })]);
		const stepUp = vi.fn(async () => true);
		transport.configure({ stepUp });
		const response = await transport.fetch(post());
		expect(stepUp).toHaveBeenCalledTimes(1);
		expect(response.status).toBe(200);
		expect(calls).toHaveLength(2);
		expect(await calls[1]?.text()).toBe(JSON.stringify({ name: "x" }));
		expect(calls[1]?.headers.get("x-request-id")).not.toBe(calls[0]?.headers.get("x-request-id"));
	});

	it("surfaces the error when the retry fails again and does not prompt twice", async () => {
		const { calls, transport } = setup([forbidden("mfa_stepup_required"), forbidden("mfa_stepup_required")]);
		const stepUp = vi.fn(async () => true);
		transport.configure({ stepUp });
		const response = await transport.fetch(post());
		expect(response.status).toBe(403);
		expect(stepUp).toHaveBeenCalledTimes(1);
		expect(calls).toHaveLength(2);
		const error = await ApiError.fromResponse(response);
		expect(error).toMatchObject({ status: 403, code: "mfa_stepup_required", requestId: "req-1" });
	});

	it("does not retry when the prompt is dismissed", async () => {
		const { calls, transport } = setup([forbidden("mfa_stepup_required")]);
		transport.configure({ stepUp: async () => false });
		const response = await transport.fetch(post());
		expect(response.status).toBe(403);
		expect(calls).toHaveLength(1);
	});

	it("redirects on mfa_enrollment_required and mfa_required", async () => {
		const { transport } = setup([forbidden("mfa_enrollment_required"), forbidden("mfa_required")]);
		const enrollmentRequired = vi.fn();
		const mfaRequired = vi.fn();
		transport.configure({ enrollmentRequired, mfaRequired });
		await transport.fetch(post());
		expect(enrollmentRequired).toHaveBeenCalledTimes(1);
		expect(mfaRequired).not.toHaveBeenCalled();
		await transport.fetch(post());
		expect(mfaRequired).toHaveBeenCalledTimes(1);
	});

	it("reports 401 with the request path", async () => {
		const { transport } = setup([json(401, { code: "unauthorized", message: "Sign in", request_id: "r" })]);
		const unauthorized = vi.fn();
		transport.configure({ unauthorized });
		await transport.fetch(new Request(`${ORIGIN}/api/v1/servers`));
		expect(unauthorized).toHaveBeenCalledWith("/api/v1/servers");
	});

	it("signs in again in place on a 401, then retries the original request once with its body", async () => {
		const { calls, transport } = setup([json(401, { code: "unauthorized", message: "Sign in", request_id: "r" }), json(200, { ok: true })]);
		const reauth = vi.fn(async () => true);
		const unauthorized = vi.fn();
		transport.configure({ reauth, unauthorized });
		const response = await transport.fetch(post());
		expect(reauth).toHaveBeenCalledWith("/api/v1/things");
		expect(unauthorized).not.toHaveBeenCalled();
		expect(response.status).toBe(200);
		expect(await calls[1]?.text()).toBe(JSON.stringify({ name: "x" }));
	});

	it("reports the 401 when the in-place sign-in is dismissed or the retry fails again", async () => {
		const first = setup([json(401, {})]);
		const unauthorized = vi.fn();
		first.transport.configure({ reauth: async () => false, unauthorized });
		expect((await first.transport.fetch(post())).status).toBe(401);
		expect(unauthorized).toHaveBeenCalledWith("/api/v1/things");

		const second = setup([json(401, {}), json(401, {})]);
		const reauth = vi.fn(async () => true);
		second.transport.configure({ reauth });
		expect((await second.transport.fetch(post())).status).toBe(401);
		expect(reauth).toHaveBeenCalledTimes(1);
	});

	it("never offers an in-place sign-in for the session probe or the sign-in calls", async () => {
		const { transport } = setup([json(401, {}), json(401, {})]);
		const reauth = vi.fn(async () => true);
		const unauthorized = vi.fn();
		transport.configure({ reauth, unauthorized });
		await transport.fetch(new Request(`${ORIGIN}/api/v1/session`));
		await transport.fetch(new Request(`${ORIGIN}/api/v1/auth/login`, { method: "POST", body: "{}" }));
		expect(reauth).not.toHaveBeenCalled();
		expect(unauthorized).toHaveBeenCalledTimes(2);
	});

	it("flags a different build once and ignores a matching one", async () => {
		const { transport, watcher } = setup([
			json(200, {}, { "x-gw-build": "build-a" }),
			json(200, {}, { "x-gw-build": "build-b" }),
			json(200, {}, { "x-gw-build": "build-b" }),
		]);
		const changes: boolean[] = [];
		watcher.store.subscribe(() => changes.push(watcher.store.value));
		await transport.fetch(new Request(`${ORIGIN}/api/v1/a`));
		expect(watcher.store.value).toBe(false);
		await transport.fetch(new Request(`${ORIGIN}/api/v1/a`));
		await transport.fetch(new Request(`${ORIGIN}/api/v1/a`));
		expect(watcher.store.value).toBe(true);
		expect(changes).toEqual([true]);
	});
});

describe("ApiError", () => {
	it("reads the request id from the body, then from the header", async () => {
		expect((await ApiError.fromResponse(json(409, { code: "conflict", message: "m", request_id: "body-id" }))).requestId).toBe("body-id");
		const plain = new Response("oops", { status: 502, headers: { "x-request-id": "hdr-id" } });
		expect(await ApiError.fromResponse(plain)).toMatchObject({ status: 502, code: "unknown", requestId: "hdr-id" });
	});
});

describe("shouldRetry", () => {
	it("retries network failures twice and never server answers", () => {
		expect(shouldRetry(0, new TypeError("Failed to fetch"))).toBe(true);
		expect(shouldRetry(1, new TypeError("Failed to fetch"))).toBe(true);
		expect(shouldRetry(2, new TypeError("Failed to fetch"))).toBe(false);
		expect(shouldRetry(0, new ApiError(404, "not_found", "m", "r"))).toBe(false);
		expect(shouldRetry(0, new ApiError(503, "internal", "m", "r"))).toBe(false);
	});
});

interface Scripted {
	status: number;
	body: unknown;
	headers?: Record<string, string>;
}

/** An `XMLHttpRequest` that answers from a script and records what was sent. */
function stubXhr(script: Scripted[]) {
	const sent: { method: string; path: string; headers: Record<string, string>; form: unknown }[] = [];
	class FakeXhr {
		public static instances = sent;
		public withCredentials = false;
		public status = 0;
		public responseText = "";
		public readonly upload: { onprogress: ((event: { lengthComputable: boolean; loaded: number; total: number }) => void) | null } = { onprogress: null };
		public onload: (() => void) | null = null;
		public onerror: (() => void) | null = null;
		#answer: Scripted | undefined;
		readonly #headers: Record<string, string> = {};
		#method = "";
		#path = "";
		public open(method: string, path: string): void {
			this.#method = method;
			this.#path = path;
		}
		public setRequestHeader(name: string, value: string): void {
			this.#headers[name] = value;
		}
		public getResponseHeader(name: string): string | null {
			return this.#answer?.headers?.[name] ?? null;
		}
		public send(form: unknown): void {
			sent.push({ method: this.#method, path: this.#path, headers: this.#headers, form });
			this.#answer = script.shift();
			if (!this.#answer) {
				this.onerror?.();
				return;
			}
			this.upload.onprogress?.({ lengthComputable: true, loaded: 1, total: 2 });
			this.status = this.#answer.status;
			this.responseText = JSON.stringify(this.#answer.body);
			this.onload?.();
		}
	}
	vi.stubGlobal("XMLHttpRequest", FakeXhr);
	return sent;
}

describe("ApiTransport.upload", () => {
	afterEach(() => vi.unstubAllGlobals());

	const form = () => {
		const data = new FormData();
		data.append("version", "1.0");
		return data;
	};

	it("stamps the CSRF and request id headers and reports progress", async () => {
		const sent = stubXhr([{ status: 201, body: { id: "f1" } }]);
		const transport = new ApiTransport(new BuildWatcher("build-a"));
		const progress: number[] = [];
		const response = await transport.upload("/api/v1/games/g1/files", form, (fraction) => progress.push(fraction));
		expect(response.status).toBe(201);
		expect(await response.json()).toEqual({ id: "f1" });
		expect(sent[0]?.headers["x-gw-csrf"]).toBe("1");
		expect(sent[0]?.headers["x-request-id"]).toBeTruthy();
		expect(progress).toEqual([0.5]);
	});

	it("asks for a sign-in on 401 and sends the form again once", async () => {
		const sent = stubXhr([
			{ status: 401, body: { code: "unauthorized", message: "no" } },
			{ status: 201, body: { id: "f1" } },
		]);
		const transport = new ApiTransport(new BuildWatcher("build-a"));
		const reauth = vi.fn(async () => true);
		transport.configure({ reauth });
		const response = await transport.upload("/api/v1/games/g1/files", form);
		expect(reauth).toHaveBeenCalledWith("/api/v1/games/g1/files");
		expect(response.status).toBe(201);
		expect(sent).toHaveLength(2);
		expect(sent[1]?.headers["x-request-id"]).not.toBe(sent[0]?.headers["x-request-id"]);
	});

	it("reports an expired session when the sign-in is refused", async () => {
		stubXhr([{ status: 401, body: { code: "unauthorized", message: "no" } }]);
		const transport = new ApiTransport(new BuildWatcher("build-a"));
		const unauthorized = vi.fn();
		transport.configure({ reauth: async () => false, unauthorized });
		expect((await transport.upload("/api/v1/games/g1/files", form)).status).toBe(401);
		expect(unauthorized).toHaveBeenCalledWith("/api/v1/games/g1/files");
	});

	it("prompts for a step-up on mfa_stepup_required and retries once", async () => {
		const sent = stubXhr([
			{ status: 403, body: { code: "mfa_stepup_required", message: "m" } },
			{ status: 201, body: { id: "f1" } },
		]);
		const transport = new ApiTransport(new BuildWatcher("build-a"));
		const stepUp = vi.fn(async () => true);
		transport.configure({ stepUp });
		expect((await transport.upload("/api/v1/games/g1/files", form)).status).toBe(201);
		expect(stepUp).toHaveBeenCalledTimes(1);
		expect(sent).toHaveLength(2);
	});

	it("rejects with a network error when the request cannot be sent", async () => {
		stubXhr([]);
		const transport = new ApiTransport(new BuildWatcher("build-a"));
		await expect(transport.upload("/api/v1/games/g1/files", form)).rejects.toMatchObject({ status: 0, code: "network" });
	});
});
