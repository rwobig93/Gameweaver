import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Stack } from "@/components/layout";
import { Button, Text, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { serversApi } from "../api";

/** Phase an install or update reports while SteamCMD waits for a code. */
export const STEAM_GUARD_PHASE = "awaiting_steam_guard";

const CODE_PATTERN = /^[A-Za-z0-9]{1,32}$/;

/** Asks for the Steam Guard code an install is waiting for and relays it; the server accepts it only from the person who started the activity or the Steam account's owner. */
export function SteamGuardPrompt({ activityId, serverId }: { activityId: string; serverId: string }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [code, setCode] = useState("");
	const [error, setError] = useState<string | null>(null);
	const trimmed = code.trim();
	const invalid = trimmed !== "" && !CODE_PATTERN.test(trimmed);

	const send = useMutation({
		mutationFn: () => serversApi.sendSteamGuardCode(activityId, trimmed),
		onSuccess: () => {
			setCode("");
			setError(null);
			toast({ title: "Code sent", description: "The install continues when Steam accepts it.", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.activity(serverId) });
			void client.invalidateQueries({ queryKey: queryKeys.activity.all() });
		},
		onError: (failure) => setError(describeError(failure).message),
	});

	return (
		<form
			aria-label="Steam Guard prompt"
			onSubmit={(event) => {
				event.preventDefault();
				if (trimmed !== "" && !invalid) {
					send.mutate();
				}
			}}
		>
			<Stack>
				<Text>Steam wants a Steam Guard code before it continues. Enter the code from the email or the Steam mobile app.</Text>
				<TextField
					label="Steam Guard code"
					value={code}
					autoComplete="one-time-code"
					inputMode="text"
					spellCheck={false}
					maxLength={32}
					error={invalid ? "Letters and digits only" : undefined}
					onChange={(event) => setCode(event.target.value)}
				/>
				{error ? (
					<Text tone="error" role="alert">
						{error}
					</Text>
				) : null}
				<div>
					<Button type="submit" variant="filled" pending={send.isPending} disabled={trimmed === "" || invalid}>
						Send code
					</Button>
				</div>
			</Stack>
		</form>
	);
}
