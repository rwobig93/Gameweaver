import { KeyValueList } from "@/components/data";
import { Alert, Text } from "@/components/ui";
import type { PortPreviewData } from "./api";

const ROLE_LABELS = { game: "Game", peer: "Peer", query: "Query", rcon: "RCON" } as const;

export interface PortPreviewProps {
	preview: PortPreviewData | null | undefined;
	loading?: boolean;
}

/** The ports a new server would get on the chosen host. */
export function PortPreview({ preview, loading = false }: PortPreviewProps) {
	if (loading && !preview) {
		return <Text tone="muted">Checking free ports</Text>;
	}
	if (!preview) {
		return <Text tone="muted">Choose a host to see its ports.</Text>;
	}
	switch (preview.state) {
		case "not_needed":
			return <Text tone="muted">This game needs no ports.</Text>;
		case "no_ranges":
			return <Text tone="muted">The host has no port ranges set, so the server gets no ports until an admin sets them.</Text>;
		case "exhausted":
			return <Alert tone="error">The host has no free ports for this game.</Alert>;
		case "ports":
			return (
				<KeyValueList
					label="Ports the server would get"
					items={preview.ports.map((port) => ({ label: ROLE_LABELS[port.role], value: `${port.port}/${port.transports.join("+")}` }))}
				/>
			);
		default:
			return null;
	}
}
