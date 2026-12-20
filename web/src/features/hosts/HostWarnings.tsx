import { useState } from "react";
import { MdWarning } from "react-icons/md";
import type { HostDetail } from "./api";
import { certificateState, formatDateTime } from "./format";
import classes from "./Hosts.module.css";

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
		<section className={classes.stack} aria-label="Host warnings">
			{host.warnings.map((warning) => (
				<div key={`${warning.kind}:${warning.message}`} className={warning.kind === "isolation_none" ? classes.danger : classes.warning} role="note">
					<strong>
						<MdWarning aria-hidden="true" /> {TITLES[warning.kind] ?? "Host warning"}
					</strong>
					<p>{warning.message}</p>
				</div>
			))}
			{certificate === "soon" || certificate === "expired" ? (
				<div className={classes.warning} role="note">
					<strong>
						<MdWarning aria-hidden="true" /> {certificate === "expired" ? "Client certificate expired" : "Client certificate expires soon"}
					</strong>
					<p>
						{certificate === "expired" ? "It ended" : "It ends"} {formatDateTime(host.certificate_expires_at)}.{" "}
						{host.status === "online" ? "Woven renews it while connected." : "The host must connect to renew it, or it has to be enrolled again."}
					</p>
				</div>
			) : null}
		</section>
	);
}
