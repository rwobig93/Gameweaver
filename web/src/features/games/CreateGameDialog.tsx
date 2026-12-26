import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Stack } from "@/components/layout";
import { Alert, Button, Dialog, DialogClose, Select, TextArea, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type CreateGame, type Game, gamesApi } from "./api";
import { SYSTEM_REQUIRED, SystemsField } from "./SystemsField";

export interface CreateGameDialogProps {
	onCreated: (game: Game) => void;
}

function numberOrNull(text: string): number | null {
	return /^\d{1,12}$/.test(text.trim()) ? Number(text.trim()) : null;
}

/** The form for adding a game by hand; manual games get their files and version check on the detail page. */
export function CreateGameDialog({ onCreated }: CreateGameDialogProps) {
	const client = useQueryClient();
	const [open, setOpen] = useState(false);
	const [name, setName] = useState("");
	const [source, setSource] = useState("manual");
	const [appId, setAppId] = useState("");
	const [serverAppId, setServerAppId] = useState("");
	const [storeUrl, setStoreUrl] = useState("");
	const [description, setDescription] = useState("");
	// null until a box was used, so an untouched form shows no error
	const [systems, setSystems] = useState<{ linux: boolean; windows: boolean } | null>(null);
	const linux = systems?.linux ?? false;
	const windows = systems?.windows ?? false;
	const noSystem = !linux && !windows;
	const [serverError, setServerError] = useState<string | null>(null);

	const steam = source === "steam";
	const nameError = name.trim() === "" ? "Enter a name" : undefined;
	const serverAppError = steam && numberOrNull(serverAppId) === null ? "Enter the numeric Steam app id of the dedicated server" : undefined;
	const invalid = Boolean(nameError || serverAppError || noSystem);

	const create = useMutation({
		mutationFn: () => {
			const body: CreateGame = {
				name: name.trim(),
				source_kind: source,
				description,
				store_url: storeUrl.trim(),
				supports_linux: linux,
				supports_windows: windows,
				...(steam ? { steam_app_id: numberOrNull(appId), steam_server_app_id: numberOrNull(serverAppId) } : {}),
			};
			return gamesApi.create(body);
		},
		onSuccess: (game) => {
			void client.invalidateQueries({ queryKey: queryKeys.catalogue.games() });
			setOpen(false);
			onCreated(game);
		},
		onError: (error) => setServerError(describeError(error).message),
	});

	return (
		<Dialog
			open={open}
			onOpenChange={(next) => {
				setOpen(next);
				setServerError(null);
			}}
			trigger={<Button variant="filled">Create game</Button>}
			title="Create a game"
			description="Manual games bring their own files and version check. Steam games are normally added by the Steam sync."
		>
			<form
				onSubmit={(event) => {
					event.preventDefault();
					if (!invalid) {
						setServerError(null);
						create.mutate();
					}
				}}
			>
				<Stack>
					<TextField
						label="Name"
						value={name}
						maxLength={128}
						error={name === "" ? undefined : nameError}
						onChange={(e) => setName(e.target.value)}
					/>
					<Select
						label="Source"
						showLabel
						value={source}
						options={[
							{ value: "manual", label: "Manual" },
							{ value: "steam", label: "Steam" },
						]}
						onValueChange={setSource}
					/>
					{steam ? (
						<>
							<TextField label="Steam app id" value={appId} inputMode="numeric" onChange={(e) => setAppId(e.target.value)} hint="Optional" />
							<TextField
								label="Dedicated server app id"
								value={serverAppId}
								inputMode="numeric"
								error={serverAppId === "" ? undefined : serverAppError}
								onChange={(e) => setServerAppId(e.target.value)}
							/>
						</>
					) : null}
					<TextField label="Store page" type="url" value={storeUrl} onChange={(e) => setStoreUrl(e.target.value)} hint="Optional, https only" />
					<TextArea label="Description" maxLength={4000} rows={3} value={description} onChange={(e) => setDescription(e.target.value)} />
					<SystemsField linux={linux} windows={windows} onChange={setSystems} error={systems && noSystem ? SYSTEM_REQUIRED : undefined} />
					{serverError ? <Alert tone="error">{serverError}</Alert> : null}
					<Stack direction="row" gap="sm">
						<Button type="submit" variant="filled" pending={create.isPending} disabled={invalid}>
							Create
						</Button>
						<DialogClose asChild>
							<Button intent="neutral">Cancel</Button>
						</DialogClose>
					</Stack>
				</Stack>
			</form>
		</Dialog>
	);
}
