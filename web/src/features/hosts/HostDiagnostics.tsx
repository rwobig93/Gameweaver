import { useState } from "react";
import { EmptyState } from "@/components/ui";
import type { HostDetail } from "./api";
import { certificateState, formatDateTime } from "./format";
import classes from "./Hosts.module.css";

const STAGES: Record<string, string> = {
	tls: "TLS handshake",
	certificate: "Client certificate",
	handshake: "Woven handshake",
	session: "Session",
};

/** Connection facts that help when a host will not stay online. */
export function HostDiagnostics({ host }: { host: HostDetail }) {
	const [mounted] = useState(() => Date.now());
	const error = host.last_connection_error;
	return (
		<div className={classes.stack}>
			<dl className={classes.facts}>
				<dt>Connection</dt>
				<dd>{host.status === "online" ? `Online since ${formatDateTime(host.connected_at)}` : host.status === "disabled" ? "Disabled" : "Offline"}</dd>
				<dt>Last seen</dt>
				<dd>{formatDateTime(host.last_seen_at)}</dd>
				<dt>Protocol version</dt>
				<dd>{host.protocol ?? "-"}</dd>
				<dt>Woven version</dt>
				<dd>{host.woven_version || "unknown"}</dd>
				<dt>Client certificate</dt>
				<dd>
					{host.certificate_expires_at
						? `${certificateState(host.certificate_expires_at, mounted) === "expired" ? "Expired" : "Valid until"} ${formatDateTime(host.certificate_expires_at)}`
						: "None issued"}
				</dd>
				<dt>Warnings</dt>
				<dd>{host.warnings.length > 0 ? host.warnings.map((warning) => warning.message).join("; ") : "None"}</dd>
				<dt>Rolled-back versions</dt>
				<dd>{host.failed_versions.length > 0 ? host.failed_versions.join(", ") : "None"}</dd>
			</dl>
			{error ? (
				<div className={classes.warning} role="note">
					<strong>Last connection error</strong>
					<p>
						{STAGES[error.stage] ?? error.stage} at {formatDateTime(error.at)}
					</p>
					<p>{error.reason}</p>
				</div>
			) : (
				<EmptyState title="No connection errors" description="The server has not refused or lost a connection from this host since it started." />
			)}
		</div>
	);
}
