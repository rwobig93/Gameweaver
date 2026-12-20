import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Button, Dialog, DialogClose, Field, Switch, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type Game, type GameChanges, gamesApi } from "./api";
import classes from "./Games.module.css";

export interface EditGameDialogProps {
	game: Game;
	trigger: React.ReactElement;
}

function numberOrNull(text: string): number | null {
	return /^\d{1,12}$/.test(text.trim()) ? Number(text.trim()) : null;
}

function list(text: string): string[] {
	return text
		.split(",")
		.map((part) => part.trim())
		.filter((part) => part !== "");
}

function sameList(a: readonly string[], b: readonly string[]): boolean {
	return a.length === b.length && a.every((value, index) => value === b[index]);
}

export interface Draft {
	name: string;
	slug: string;
	description: string;
	appId: string;
	serverAppId: string;
	storeUrl: string;
	coverUrl: string;
	headerUrl: string;
	developers: string;
	publishers: string;
	genres: string;
	linux: boolean;
	windows: boolean;
}

function draftOf(game: Game): Draft {
	return {
		name: game.name,
		slug: game.slug,
		description: game.description,
		appId: game.steam_app_id === null ? "" : String(game.steam_app_id),
		serverAppId: game.steam_server_app_id === null ? "" : String(game.steam_server_app_id),
		storeUrl: game.store_url,
		coverUrl: game.cover_image_url,
		headerUrl: game.header_image_url,
		developers: game.developers.join(", "),
		publishers: game.publishers.join(", "),
		genres: game.genres.join(", "),
		linux: game.supports_linux,
		windows: game.supports_windows,
	};
}

/** The fields of `draft` that differ from `game`; empty when nothing changed. */
export function changesOf(game: Game, draft: Draft): GameChanges {
	const changes: GameChanges = {};
	if (draft.name.trim() !== game.name) {
		changes.name = draft.name.trim();
	}
	if (draft.slug.trim() !== game.slug) {
		changes.slug = draft.slug.trim();
	}
	if (draft.description !== game.description) {
		changes.description = draft.description;
	}
	const appId = numberOrNull(draft.appId);
	if (appId !== null && appId !== game.steam_app_id) {
		changes.steam_app_id = appId;
	}
	const serverAppId = numberOrNull(draft.serverAppId);
	if (serverAppId !== null && serverAppId !== game.steam_server_app_id) {
		changes.steam_server_app_id = serverAppId;
	}
	if (draft.storeUrl.trim() !== game.store_url) {
		changes.store_url = draft.storeUrl.trim();
	}
	if (draft.coverUrl.trim() !== game.cover_image_url) {
		changes.cover_image_url = draft.coverUrl.trim();
	}
	if (draft.headerUrl.trim() !== game.header_image_url) {
		changes.header_image_url = draft.headerUrl.trim();
	}
	for (const [key, text] of [
		["developers", draft.developers],
		["publishers", draft.publishers],
		["genres", draft.genres],
	] as const) {
		if (!sameList(list(text), game[key])) {
			changes[key] = list(text);
		}
	}
	if (draft.linux !== game.supports_linux) {
		changes.supports_linux = draft.linux;
	}
	if (draft.windows !== game.supports_windows) {
		changes.supports_windows = draft.windows;
	}
	return changes;
}

/** Edits a game's name, slug, description, Steam ids, OS support, images, store page and credits; only changed fields are sent. */
export function EditGameDialog({ game, trigger }: EditGameDialogProps) {
	const client = useQueryClient();
	const [open, setOpen] = useState(false);
	const [draft, setDraft] = useState(() => draftOf(game));
	const [serverError, setServerError] = useState<string | null>(null);
	const steam = game.source_kind === "steam";
	const set = (patch: Partial<Draft>) => setDraft((previous) => ({ ...previous, ...patch }));

	const changes = changesOf(game, draft);
	const nameError = draft.name.trim() === "" ? "Enter a name" : undefined;
	const slugError = draft.slug.trim() === "" ? "Enter a slug" : undefined;
	const appError = steam && draft.appId !== "" && numberOrNull(draft.appId) === null ? "Enter a numeric Steam app id" : undefined;
	const serverAppError = steam && draft.serverAppId !== "" && numberOrNull(draft.serverAppId) === null ? "Enter a numeric Steam app id" : undefined;
	const invalid = Boolean(nameError || slugError || appError || serverAppError);

	const save = useMutation({
		mutationFn: () => gamesApi.patch(game.id, changes),
		onSuccess: () => {
			void client.invalidateQueries({ queryKey: queryKeys.catalogue.game(game.id) });
			void client.invalidateQueries({ queryKey: queryKeys.catalogue.games() });
			setOpen(false);
		},
		onError: (error) => setServerError(describeError(error).message),
	});

	return (
		<Dialog
			open={open}
			onOpenChange={(next) => {
				if (next) {
					setDraft(draftOf(game));
				}
				setOpen(next);
				setServerError(null);
			}}
			trigger={trigger}
			title="Edit game"
			description="Changes apply to the catalogue entry; servers keep running."
		>
			<form
				className={classes.form}
				onSubmit={(event) => {
					event.preventDefault();
					if (!invalid && Object.keys(changes).length > 0) {
						setServerError(null);
						save.mutate();
					}
				}}
			>
				<TextField label="Name" value={draft.name} maxLength={128} error={nameError} onChange={(e) => set({ name: e.target.value })} />
				<TextField label="Slug" value={draft.slug} maxLength={64} error={slugError} onChange={(e) => set({ slug: e.target.value })} />
				{steam ? (
					<>
						<TextField
							label="Steam app id"
							value={draft.appId}
							inputMode="numeric"
							error={appError}
							onChange={(e) => set({ appId: e.target.value })}
						/>
						<TextField
							label="Dedicated server app id"
							value={draft.serverAppId}
							inputMode="numeric"
							error={serverAppError}
							onChange={(e) => set({ serverAppId: e.target.value })}
						/>
					</>
				) : null}
				<Field label="Description">
					{(control) => (
						<textarea
							{...control}
							maxLength={4000}
							rows={3}
							className={classes.textarea}
							value={draft.description}
							onChange={(e) => set({ description: e.target.value })}
						/>
					)}
				</Field>
				<TextField
					label="Store page"
					type="url"
					value={draft.storeUrl}
					hint="https only; empty removes it"
					onChange={(e) => set({ storeUrl: e.target.value })}
				/>
				<TextField
					label="Cover image"
					type="url"
					value={draft.coverUrl}
					hint="https only; empty removes it"
					onChange={(e) => set({ coverUrl: e.target.value })}
				/>
				<TextField
					label="Header image"
					type="url"
					value={draft.headerUrl}
					hint="https only; empty removes it"
					onChange={(e) => set({ headerUrl: e.target.value })}
				/>
				<TextField label="Developers" value={draft.developers} hint="Separated by commas" onChange={(e) => set({ developers: e.target.value })} />
				<TextField label="Publishers" value={draft.publishers} hint="Separated by commas" onChange={(e) => set({ publishers: e.target.value })} />
				<TextField label="Genres" value={draft.genres} hint="Separated by commas" onChange={(e) => set({ genres: e.target.value })} />
				<Switch label="Runs on Linux" checked={draft.linux} onCheckedChange={(linux) => set({ linux })} />
				<Switch label="Runs on Windows" checked={draft.windows} onCheckedChange={(windows) => set({ windows })} />
				{serverError ? (
					<p role="alert" className={classes.alert}>
						{serverError}
					</p>
				) : null}
				<div className={classes.controls}>
					<Button type="submit" variant="filled" pending={save.isPending} disabled={invalid || Object.keys(changes).length === 0}>
						Save
					</Button>
					<DialogClose asChild>
						<Button intent="secondary">Cancel</Button>
					</DialogClose>
				</div>
			</form>
		</Dialog>
	);
}
