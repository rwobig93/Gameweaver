import { useState } from "react";
import { Stack } from "@/components/layout";
import { Alert } from "@/components/ui";
import type { HostDetail } from "./api";
import { certificateState, formatDateTime } from "./format";

const TITLES: Record<string, string> = {
	isolation_none: "Game isolation is off",
	ownership_drift: "Ownership drift in the game folders",
};

/** Standing warnings the host reported and a client certificate that is about to lapse; nothing renders when there are none. */
export function HostWarnings({ host, now }: { host: HostDetail; now?: number }) {
	const [mounted] = useState(() => Date.now());
	const certificate = certificateState(host.certificate_expires_at, now ?? mounted);
	if (host.warnings.length === 0 && certificate !== "soon" && certificate !== "expired") {
		return null;
	}
	return (
		<section aria-label="Host warnings">
			<Stack gap="sm">
				{host.warnings.map((warning) => (
					<Alert
						key={`${warning.kind}:${warning.message}`}
						tone={warning.kind === "isolation_none" ? "error" : "warning"}
						role="note"
						title={TITLES[warning.kind] ?? "Host warning"}
					>
						{warning.message}
					</Alert>
				))}
				{certificate === "soon" || certificate === "expired" ? (
					<Alert tone="warning" role="note" title={certificate === "expired" ? "Client certificate expired" : "Client certificate expires soon"}>
						{certificate === "expired" ? "It ended" : "It ends"} {formatDateTime(host.certificate_expires_at)}.{" "}
						{host.status === "online" ? "Woven renews it while connected." : "The host must connect to renew it, or it has to be enrolled again."}
					</Alert>
				) : null}
			</Stack>
		</section>
	);
}
