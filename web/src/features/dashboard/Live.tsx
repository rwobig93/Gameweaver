import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTopic } from "@/lib/ws/useTopic";
import { refreshDashboard } from "./refresh";

/** Refreshes the dashboard queries when something changes on a server or host topic; renders nothing. */
export function TopicWatch({ topic }: { topic: string }) {
	const client = useQueryClient();
	const refresh = (): void => {
		void refreshDashboard(client);
	};
	useTopic(
		topic,
		(payload) => {
			if (payload.type === "server_state" || payload.type === "host_presence" || payload.type === "activity") {
				refresh();
			}
		},
		{ onResync: refresh },
	);
	return null;
}

/**
 * Keeps the order of `items` fixed while the pointer or focus is inside the returned container props, so cards do not
 * move under the cursor. New items join at the end and removed ones leave; fresh data still shows.
 */
export function useStableOrder<T extends { id: string }>(items: readonly T[]): { ordered: T[]; holdProps: HoldProps } {
	const [frozen, setFrozen] = useState<string[] | null>(null);
	const current = items.map((item) => item.id);
	const hold = (): void => setFrozen((previous) => previous ?? current);
	const release = (): void => setFrozen(null);
	let ordered = [...items];
	if (frozen) {
		const rank = new Map(frozen.map((id, index) => [id, index]));
		ordered = ordered.sort((a, b) => (rank.get(a.id) ?? Number.MAX_SAFE_INTEGER) - (rank.get(b.id) ?? Number.MAX_SAFE_INTEGER));
	}
	return { ordered, holdProps: { onMouseEnter: hold, onMouseLeave: release, onFocus: hold, onBlur: release } };
}

export interface HoldProps {
	onMouseEnter: () => void;
	onMouseLeave: () => void;
	onFocus: () => void;
	onBlur: () => void;
}
