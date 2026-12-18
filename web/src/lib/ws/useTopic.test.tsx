import { act, render } from "@testing-library/react";
import { type TopicListener, wsManager } from "./manager";
import { useTopic } from "./useTopic";

function Probe({ topic, onEvent }: { topic: string | null; onEvent: (seq: number) => void }) {
	useTopic(topic, (_payload, seq) => onEvent(seq));
	return null;
}

describe("useTopic", () => {
	afterEach(() => vi.restoreAllMocks());

	it("delivers events that arrive in one frame together and unsubscribes on unmount", () => {
		let frame: FrameRequestCallback | undefined;
		vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
			frame = callback;
			return 1;
		});
		vi.stubGlobal("cancelAnimationFrame", () => undefined);
		let listener: TopicListener | undefined;
		const unsubscribe = vi.fn();
		vi.spyOn(wsManager, "subscribe").mockImplementation((_topic, next) => {
			listener = next;
			return unsubscribe;
		});
		const seen: number[] = [];
		const { unmount } = render(<Probe topic="system" onEvent={(seq) => seen.push(seq)} />);
		listener?.onEvent({} as never, 1);
		listener?.onEvent({} as never, 2);
		expect(seen).toEqual([]);
		act(() => frame?.(0));
		expect(seen).toEqual([1, 2]);
		unmount();
		expect(unsubscribe).toHaveBeenCalledTimes(1);
		vi.unstubAllGlobals();
	});

	it("stays unsubscribed for a null topic", () => {
		const subscribe = vi.spyOn(wsManager, "subscribe");
		render(<Probe topic={null} onEvent={() => undefined} />);
		expect(subscribe).not.toHaveBeenCalled();
	});
});
