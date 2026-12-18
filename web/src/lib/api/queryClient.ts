import { MutationCache, QueryClient } from "@tanstack/react-query";
import { ApiError } from "./errors";

const STALE_MS = 15_000;
const MAX_NETWORK_RETRIES = 2;

type ErrorReporter = (error: Error) => void;

/** Routes failed mutations to one reporter (the toast), set once by the UI. */
export class MutationErrorSink {
	#reporter: ErrorReporter | null = null;

	public set reporter(next: ErrorReporter | null) {
		this.#reporter = next;
	}

	public report(error: Error): void {
		this.#reporter?.(error);
	}
}

export const mutationErrors = new MutationErrorSink();

/** Server answers (4xx and 5xx) are final; only failures to reach the server retry. */
export function shouldRetry(failureCount: number, error: unknown): boolean {
	return !(error instanceof ApiError) && failureCount < MAX_NETWORK_RETRIES;
}

export function createQueryClient(sink: MutationErrorSink = mutationErrors): QueryClient {
	return new QueryClient({
		defaultOptions: { queries: { staleTime: STALE_MS, retry: shouldRetry }, mutations: { retry: false } },
		mutationCache: new MutationCache({
			onError: (error, _variables, _context, mutation) => {
				if (mutation.options.onError === undefined) {
					sink.report(error);
				}
			},
		}),
	});
}

export const queryClient = createQueryClient();
