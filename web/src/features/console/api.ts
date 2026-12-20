import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";
import type { ConsoleStream } from "@/lib/protocol/gen/woven/ConsoleStream";

export type ConsoleSnapshot = components["schemas"]["ConsoleView"];
export type RconReply = components["schemas"]["RconView"];
export type LogList = components["schemas"]["LogList"];
export type LogEntry = components["schemas"]["LogView"];
export type LogTail = components["schemas"]["TailView"];

const STREAMS: readonly string[] = ["stdout", "stderr", "input"];

/** The schema types a line's stream as a string; an unknown origin reads as plain output. */
export function toStream(value: string): ConsoleStream {
	return STREAMS.includes(value) ? (value as ConsoleStream) : "stdout";
}

/** Largest tail the server returns. */
export const MAX_TAIL = 256;

/** Calls behind the console and the log viewer. */
export class ConsoleApi {
	/** The buffered history; `step` selects a non-primary launch step, leave it out for the primary stream. */
	public async snapshot(id: string, sinceSeq?: number, step?: string): Promise<ConsoleSnapshot> {
		const query = { ...(sinceSeq === undefined ? {} : { since_seq: sinceSeq }), ...(step === undefined ? {} : { step }) };
		return unwrap(await api.GET("/api/v1/servers/{id}/console", { params: { path: { id }, query } }));
	}

	/** The one place that sends console input; `step` addresses a non-primary launch step, leave it out for the primary stream. */
	public async input(id: string, line: string, step?: string): Promise<void> {
		const body = step === undefined ? { line } : { line, step };
		unwrap(await api.POST("/api/v1/servers/{id}/console", { params: { path: { id } }, body }));
	}

	public async rcon(id: string, command: string): Promise<RconReply> {
		return unwrap(await api.POST("/api/v1/servers/{id}/rcon", { params: { path: { id } }, body: { command } }));
	}

	public async logs(id: string): Promise<LogList> {
		return unwrap(await api.GET("/api/v1/servers/{id}/logs", { params: { path: { id } } }));
	}

	public async tail(id: string, key: string, lines: number): Promise<LogTail> {
		const query = { key, tail: Math.min(MAX_TAIL, Math.max(1, lines)) };
		return unwrap(await api.GET("/api/v1/servers/{id}/logs/download", { params: { path: { id }, query } })) as LogTail;
	}

	/** Same-origin URL that downloads a whole log as an attachment. */
	public downloadUrl(id: string, key: string): string {
		return `/api/v1/servers/${encodeURIComponent(id)}/logs/download?key=${encodeURIComponent(key)}`;
	}
}

export const consoleApi = new ConsoleApi();
