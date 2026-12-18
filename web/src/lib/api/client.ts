import createClient from "openapi-fetch";
import { BUILD_ID } from "@/app/buildId";
import type { paths } from "@/lib/api/gen/schema";
import { Observable } from "@/lib/Observable";
import { ApiError, ErrorCodes } from "./errors";

const BUILD_HEADER = "x-gw-build";
const REQUEST_ID_HEADER = "x-request-id";
const CSRF_HEADER = "x-gw-csrf";
const SAFE_METHODS = new Set(["GET", "HEAD", "OPTIONS"]);
const MFA_PATH = "/api/v1/auth/mfa";

/** Requests that are answered without a session on purpose, so a 401 there is a sign-in error and not an expiry. */
function isSessionFreePath(path: string): boolean {
	return path === "/api/v1/session" || path.startsWith("/api/v1/auth/");
}

/** Reactions to responses that are the same on every screen. All are optional so tests and non-UI callers can omit them. */
export interface ApiHandlers {
	/** The session is gone; `path` is the request path so sign-in calls can be told apart. */
	unauthorized?: (path: string) => void;
	/** The second factor of the sign-in is outstanding. */
	mfaRequired?: () => void;
	/** The account must enroll a second factor before continuing. */
	enrollmentRequired?: () => void;
	/** Asks the user for a fresh second factor; resolves true when the session was confirmed. */
	stepUp?: () => Promise<boolean>;
	/** Asks the user to sign in again in place; resolves true when a new session exists and the request may run once more. */
	reauth?: (path: string) => Promise<boolean>;
}

/** Tells whether the server runs a different build than the bundle in this tab. */
export class BuildWatcher {
	readonly #stale = new Observable<boolean>(false);
	readonly #buildId: string;

	public constructor(buildId: string) {
		this.#buildId = buildId;
	}

	public get store(): Observable<boolean> {
		return this.#stale;
	}

	/** A development bundle has no build id to compare. */
	public check(response: Response): void {
		const server = response.headers.get(BUILD_HEADER);
		if (server && this.#buildId !== "dev" && server !== this.#buildId) {
			this.#stale.set(true);
		}
	}
}

/**
 * The `fetch` that openapi-fetch uses: stamps CSRF and request id headers, watches the build header and applies
 * the global 401 and 403 rules. A step-up prompt or an in-place sign-in retries the original request once.
 */
export class ApiTransport {
	#handlers: ApiHandlers = {};
	readonly #watcher: BuildWatcher;

	public constructor(watcher: BuildWatcher) {
		this.#watcher = watcher;
	}

	public configure(handlers: ApiHandlers): void {
		this.#handlers = handlers;
	}

	public readonly fetch = async (request: Request): Promise<Response> => {
		const path = new URL(request.url).pathname;
		if (!SAFE_METHODS.has(request.method.toUpperCase())) {
			request.headers.set(CSRF_HEADER, "1");
		}
		request.headers.set(REQUEST_ID_HEADER, crypto.randomUUID());
		const retry = request.clone();

		const response = await globalThis.fetch(request);
		this.#watcher.check(response);
		if (response.status === 401) {
			if (this.#handlers.reauth && !isSessionFreePath(path) && (await this.#handlers.reauth(path))) {
				retry.headers.set(REQUEST_ID_HEADER, crypto.randomUUID());
				const second = await globalThis.fetch(retry);
				this.#watcher.check(second);
				return second;
			}
			this.#handlers.unauthorized?.(path);
			return response;
		}
		if (response.status !== 403) {
			return response;
		}

		const error = await ApiError.fromResponse(response);
		if (error.code === ErrorCodes.mfaStepUpRequired && path !== MFA_PATH && this.#handlers.stepUp) {
			if (await this.#handlers.stepUp()) {
				retry.headers.set(REQUEST_ID_HEADER, crypto.randomUUID());
				const second = await globalThis.fetch(retry);
				this.#watcher.check(second);
				return second;
			}
		} else if (error.code === ErrorCodes.mfaRequired) {
			this.#handlers.mfaRequired?.();
		} else if (error.code === ErrorCodes.mfaEnrollmentRequired) {
			this.#handlers.enrollmentRequired?.();
		}
		return response;
	};
}

export const buildWatcher = new BuildWatcher(BUILD_ID);
export const apiTransport = new ApiTransport(buildWatcher);

/** Typed REST client over the generated OpenAPI schema; wrap calls in `unwrap` inside query functions. */
export const api = createClient<paths>({
	baseUrl: globalThis.location?.origin ?? "",
	credentials: "same-origin",
	fetch: apiTransport.fetch,
});

/** Returns `data` of an openapi-fetch result or throws the `ApiError` it carries. */
export function unwrap<T>(result: { data?: T; error?: unknown; response: Response }): T {
	if (!result.response.ok) {
		throw ApiError.fromResult(result.error, result.response);
	}
	return result.data as T;
}
