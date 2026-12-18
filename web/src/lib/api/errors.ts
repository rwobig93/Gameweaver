import type { components } from "@/lib/api/gen/schema";

export type ApiErrorBody = components["schemas"]["ApiErrorBody"];

/** Stable error codes the client reacts to globally. */
export const ErrorCodes = {
	unauthorized: "unauthorized",
	mfaRequired: "mfa_required",
	mfaStepUpRequired: "mfa_stepup_required",
	mfaEnrollmentRequired: "mfa_enrollment_required",
} as const;

/** An error answer from the server; `message` is server text and must only be rendered as text. */
export class ApiError extends Error {
	public readonly status: number;
	public readonly code: string;
	public readonly requestId: string;

	public constructor(status: number, code: string, message: string, requestId: string) {
		super(message);
		this.name = "ApiError";
		this.status = status;
		this.code = code;
		this.requestId = requestId;
	}

	public static isBody(value: unknown): value is ApiErrorBody {
		if (typeof value !== "object" || value === null) {
			return false;
		}
		const body = value as Record<string, unknown>;
		return typeof body.code === "string" && typeof body.message === "string";
	}

	/** Reads the `{code, message, request_id}` body; falls back to the response headers and status when the body is not that shape. */
	public static async fromResponse(response: Response): Promise<ApiError> {
		let body: unknown = null;
		try {
			body = await response.clone().json();
		} catch {
			body = null;
		}
		const headerId = response.headers.get("x-request-id") ?? "";
		if (ApiError.isBody(body)) {
			return new ApiError(response.status, body.code, body.message, typeof body.request_id === "string" ? body.request_id : headerId);
		}
		return new ApiError(response.status, "unknown", `The server answered with HTTP ${response.status}`, headerId);
	}

	/** Turns the `error` of an openapi-fetch result into an `ApiError`. */
	public static fromResult(error: unknown, response: Response): ApiError {
		if (ApiError.isBody(error)) {
			return new ApiError(response.status, error.code, error.message, error.request_id || (response.headers.get("x-request-id") ?? ""));
		}
		return new ApiError(response.status, "unknown", `The server answered with HTTP ${response.status}`, response.headers.get("x-request-id") ?? "");
	}
}
