import { ApiError } from "./errors";

/** Text and request id to show for any thrown value; server text is only ever rendered as text. */
export function describeError(error: unknown): { message: string; requestId?: string } {
	if (error instanceof ApiError) {
		return error.requestId ? { message: error.message, requestId: error.requestId } : { message: error.message };
	}
	return { message: error instanceof Error ? error.message : "Something went wrong" };
}
