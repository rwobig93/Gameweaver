import { useEffect, useEffectEvent } from "react";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import type { ConnectionState } from "./manager";
import { wsManager } from "./manager";
import { useConnectionState } from "./useConnectionState";

export interface UseTopicOptions {
	/** Called when the server confirms the subscription, also after a reconnect. */
	onSubscribed?: () => void;
	/** Called after the topic's mapped queries were invalidated because events were missed. */
	onResync?: () => void;
	/** Called when the server withdrew access to the topic. */
	onDenied?: () => void;
}

/**
 * Subscribes to a topic for as long as the component is mounted. Events that arrive between two animation frames are
 * delivered together in one frame, in order. Pass `null` to stay unsubscribed.
 */
export function useTopic(topic: string | null, onEvent: (payload: EventPayload, seq: number) => void, options: UseTopicOptions = {}): ConnectionState {
	const handleEvent = useEffectEvent(onEvent);
	const handleSubscribed = useEffectEvent(() => options.onSubscribed?.());
	const handleResync = useEffectEvent(() => options.onResync?.());
	const handleDenied = useEffectEvent(() => options.onDenied?.());

	useEffect(() => {
		if (topic === null) {
			return;
		}
		let queue: Array<[EventPayload, number]> = [];
		let frame = 0;
		const flush = (): void => {
			frame = 0;
			const batch = queue;
			queue = [];
			for (const [payload, seq] of batch) {
				handleEvent(payload, seq);
			}
		};
		const unsubscribe = wsManager.subscribe(topic, {
			onEvent: (payload, seq) => {
				queue.push([payload, seq]);
				frame ||= requestAnimationFrame(flush);
			},
			onSubscribed: () => handleSubscribed(),
			onResync: () => handleResync(),
			onDenied: () => handleDenied(),
		});
		return () => {
			unsubscribe();
			cancelAnimationFrame(frame);
		};
	}, [topic]);

	return useConnectionState();
}
