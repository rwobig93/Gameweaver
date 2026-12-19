import { useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useState } from "react";
import { queryKeys } from "@/lib/api/keys";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import type { ConnectionState } from "@/lib/ws/manager";
import { useTopic } from "@/lib/ws/useTopic";
import { type ConsoleSnapshot, consoleApi, toStream } from "./api";
import { BUFFER_CAP, ConsoleBuffer, type ConsoleItem } from "./buffer";

export interface ConsoleStream {
	items: ConsoleItem[];
	/** Items ever received; grows past the buffer cap. */
	total: number;
	connection: ConnectionState;
	loading: boolean;
	error: Error | null;
	/** The server dropped older lines before this history began. */
	truncated: boolean;
	/** Adds a client-side line such as an RCON reply. */
	addNote: (text: string) => void;
	clear: () => void;
	/** Fetches the history again. */
	reload: () => void;
}

/** Topic of a server's console; the primary step has no suffix. */
export function consoleTopic(serverId: string, step?: string | null): string {
	return step ? `console:${serverId}:${step}` : `console:${serverId}`;
}

interface View {
	key: string;
	items: ConsoleItem[];
	total: number;
	truncated: boolean;
	loading: boolean;
	error: Error | null;
}

const EMPTY: ConsoleItem[] = [];

function snapshotItems(snapshot: ConsoleSnapshot): ConsoleItem[] {
	const lines: ConsoleItem[] = snapshot.lines.map((line) => ({
		kind: "line",
		id: `l${line.seq}`,
		seq: line.seq,
		at: line.at,
		stream: toStream(line.stream),
		text: line.text,
	}));
	const gaps: ConsoleItem[] = snapshot.gaps.map((gap) => ({ kind: "gap", id: `g${gap.after_seq}`, afterSeq: gap.after_seq, lost: gap.lost ?? null }));
	return [...lines, ...gaps];
}

/**
 * Live console of a server. Events are applied to a bounded buffer and published once per frame. The history comes from
 * the REST snapshot, which is fetched again after a `resync_required`. Other launch steps have no snapshot yet, so they
 * only show what arrives on their topic.
 */
export function useConsoleStream(serverId: string, step?: string | null, options: { cap?: number; enabled?: boolean } = {}): ConsoleStream {
	const { cap = BUFFER_CAP, enabled = true } = options;
	const topic = consoleTopic(serverId, step);
	const queryClient = useQueryClient();
	const bufferRef = useRef(new ConsoleBuffer(cap));
	const scheduledRef = useRef(false);
	const patchRef = useRef<Partial<View>>({});
	const [view, setView] = useState<View>({ key: topic, items: EMPTY, total: 0, truncated: false, loading: true, error: null });
	const epochRef = useRef<string | null>(null);

	const publish = useCallback(
		(patch: Partial<View> = {}) => {
			patchRef.current = { ...patchRef.current, ...patch };
			if (scheduledRef.current) {
				return;
			}
			scheduledRef.current = true;
			queueMicrotask(() => {
				scheduledRef.current = false;
				const buffer = bufferRef.current;
				const pending = patchRef.current;
				patchRef.current = {};
				setView((prev) => ({ ...prev, ...pending, key: topic, items: buffer.snapshot(), total: buffer.total }));
			});
		},
		[topic],
	);

	const loadSnapshot = useCallback(async () => {
		if (step) {
			publish({ loading: false });
			return;
		}
		const buffer = bufferRef.current;
		try {
			const snapshot = await queryClient.fetchQuery({
				queryKey: queryKeys.serverConsole.snapshot(serverId, null),
				queryFn: () => consoleApi.snapshot(serverId),
				staleTime: 0,
			});
			if (bufferRef.current !== buffer) {
				return;
			}
			const restarted = epochRef.current !== null && epochRef.current !== snapshot.epoch;
			epochRef.current = snapshot.epoch;
			buffer.replace(snapshotItems(snapshot), snapshot.last_seq, restarted);
			publish({ loading: false, error: null, truncated: snapshot.truncated });
		} catch (error) {
			if (bufferRef.current === buffer) {
				publish({ loading: false, error: error instanceof Error ? error : new Error(String(error)) });
			}
		}
	}, [serverId, step, queryClient, publish]);

	useEffect(() => {
		bufferRef.current = new ConsoleBuffer(cap);
		epochRef.current = null;
		if (enabled) {
			void loadSnapshot();
		}
	}, [cap, enabled, loadSnapshot]);

	const connection = useTopic(
		enabled ? topic : null,
		(payload: EventPayload) => {
			const buffer = bufferRef.current;
			if (payload.type === "console_lines") {
				buffer.append(payload.first_seq, payload.lines);
			} else if (payload.type === "console_gap") {
				buffer.gap(payload.after_seq, payload.lost ?? null);
			} else {
				return;
			}
			publish();
		},
		{ onResync: () => void loadSnapshot() },
	);

	const current = view.key === topic;
	return {
		items: current ? view.items : EMPTY,
		total: current ? view.total : 0,
		connection,
		loading: current ? view.loading : true,
		error: current ? view.error : null,
		truncated: current ? view.truncated : false,
		addNote: (text: string) => {
			bufferRef.current.note(text);
			publish();
		},
		reload: () => void loadSnapshot(),
		clear: () => {
			bufferRef.current.clear();
			publish();
		},
	};
}
