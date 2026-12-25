import { Section, Stack } from "@/components/layout";
import { Button, ConfirmDestructive, Text } from "@/components/ui";
import type { HostDetail } from "./api";

export interface HostDangerZoneProps {
	host: HostDetail;
	onDisable: () => Promise<void>;
	onDelete: () => Promise<void>;
}

/** Disabling and deleting a host, kept away from the everyday actions. */
export function HostDangerZone({ host, onDisable, onDelete }: HostDangerZoneProps) {
	return (
		<Section title="Danger zone" tone="error">
			<Text tone="muted">Disabling disconnects the host until it is enrolled again. Deleting removes it and its grants.</Text>
			<Stack direction="row" gap="sm">
				{host.enabled ? (
					<ConfirmDestructive
						trigger={<Button intent="warning">Disable</Button>}
						targetName={host.name}
						verb="Disable"
						consequences="Its certificates are revoked and its connection is closed. A disabled host cannot reconnect and must be enrolled again with a new token."
						onConfirm={onDisable}
					/>
				) : null}
				<ConfirmDestructive
					trigger={<Button intent="error">Delete</Button>}
					targetName={host.name}
					verb="Delete"
					requireTyping
					consequences="The host and the grants on it are removed and its certificates are revoked. Game servers on it are no longer managed."
					onConfirm={onDelete}
				/>
			</Stack>
		</Section>
	);
}
