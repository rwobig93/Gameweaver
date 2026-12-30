import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Stack } from "@/components/layout";
import { Alert, Button } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { type Server, serversApi } from "./api";
import { useFailureToast } from "./notify";

export interface LicenseQuestionProps {
	server: Server;
	/** Where the license is published. */
	url: string | null;
	game: string;
	canAccept: boolean;
}

/** Asks for the license of the game, which Gameweaver never accepts for anybody. */
export function LicenseQuestion({ server, url, game, canAccept }: LicenseQuestionProps) {
	const client = useQueryClient();
	const fail = useFailureToast();
	const accept = useMutation({
		mutationFn: () => serversApi.patch(server, { eula_accepted: true }),
		onSettled: () => client.invalidateQueries({ queryKey: queryKeys.servers.detail(server.id) }),
		onError: (error) => fail("Could not accept the license agreement", error),
	});
	return (
		<Alert tone="warning" role="note">
			<Stack gap="sm">
				<span>
					Nobody accepted the license agreement of {game} for this server. Until somebody does, it is not installed, updated, started or restarted. A
					running server keeps running.
				</span>
				{url?.startsWith("https://") ? (
					<a href={url} target="_blank" rel="noopener noreferrer">
						Read the license agreement (opens in a new tab)
					</a>
				) : null}
				{canAccept ? (
					<div>
						<Button intent="neutral" onClick={() => accept.mutate()} disabled={accept.isPending}>
							I accept the license agreement
						</Button>
					</div>
				) : null}
			</Stack>
		</Alert>
	);
}
