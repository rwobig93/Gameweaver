import { useState } from "react";
import { KeyValueList } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Alert, EmptyState } from "@/components/ui";
import type { HostDetail } from "./api";
import { certificateState, formatDateTime } from "./format";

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
		<Stack gap="lg">
			<Section title="Connection">
				<KeyValueList
					items={[
						{
							label: "Connection",
							value:
								host.status === "online"
									? `Online since ${formatDateTime(host.connected_at)}`
									: host.status === "disabled"
										? "Disabled"
										: "Offline",
						},
						{ label: "Last seen", value: formatDateTime(host.last_seen_at) },
						{
							label: "Client certificate",
							value: host.certificate_expires_at
								? `${certificateState(host.certificate_expires_at, mounted) === "expired" ? "Expired" : "Valid until"} ${formatDateTime(host.certificate_expires_at)}`
								: "None issued",
						},
						{ label: "Rolled-back versions", value: host.failed_versions.length > 0 ? host.failed_versions.join(", ") : "None" },
					]}
				/>
			</Section>
			{error ? (
				<Alert tone="warning" role="note" title="Last connection error">
					<p>
						{STAGES[error.stage] ?? error.stage} at {formatDateTime(error.at)}
					</p>
					<p>{error.reason}</p>
				</Alert>
			) : (
				<EmptyState title="No connection errors" description="The server has not refused or lost a connection from this host since it started." />
			)}
		</Stack>
	);
}
