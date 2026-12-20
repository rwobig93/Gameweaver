import type { HostDetail } from "./api";
import { WovenUpdateAction } from "./WovenUpdateAction";

/** Where the Woven update action is mounted in the host header. */
export function HostUpdateSlot({ host }: { host: HostDetail }) {
	return <WovenUpdateAction host={host} />;
}
