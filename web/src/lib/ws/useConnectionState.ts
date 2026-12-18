import { useSyncExternalStore } from "react";
import { type ConnectionState, wsManager } from "./manager";

/** The live connection state of the tab's socket. */
export function useConnectionState(): ConnectionState {
	return useSyncExternalStore(wsManager.state.subscribe, wsManager.state.getSnapshot);
}
