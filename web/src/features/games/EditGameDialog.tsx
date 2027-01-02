import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Stack } from "@/components/layout";
import { Alert, AlertDialog, Button, Dialog, type GameArtKind, TextArea, TextField } from "@/components/ui";
import { UnsavedGuard } from "@/features/account/UnsavedGuard";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { type Game, type GameChanges, gamesApi, type ImageWarning } from "./api";
import classes from "./EditGameDialog.module.css";
import { GameImageField, IMAGE_LABEL } from "./GameImageField";
import { SYSTEM_REQUIRED, SystemsField } from "./SystemsField";
import { IMAGE_KINDS, imageError, useGameImages } from "./useGameImages";

const LINK_FIELD = { cover: "coverUrl", header: "headerUrl" } as const;
const STORED_LINK = { cover: "cover_image_url", header: "header_image_url" } as const;
/** What an empty field does in a game that follows a catalog. */
const SOURCE_RETURNS = "Empty brings the text of the source back";
const IMAGE = { cover: "cover_image", header: "header_image" } as const;

/** What a save could not do, or could only do in part. */
interface Outcome {
	warnings: ImageWarning[];
	failed: GameArtKind[];
	/** Something was stored by this save. */
	saved: boolean;
}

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

/**
 * Edits a game's name, slug, description, Steam ids, OS support, images, store page and credits. Only changed fields are sent;
 * chosen image files are uploaded after them, and whatever fails stays in the form to be retried.
 */
export function EditGameDialog({ game, trigger }: EditGameDialogProps) {
	const client = useQueryClient();
	const [open, setOpen] = useState(false);
	const [discarding, setDiscarding] = useState(false);
	// The game as the server last answered; the form is compared with it
	const [base, setBase] = useState(game);
	const [draft, setDraft] = useState(() => draftOf(game));
	const [serverError, setServerError] = useState<string | null>(null);
	// The server refused to take a system away
	const [systemError, setSystemError] = useState<string | null>(null);
	const [outcome, setOutcome] = useState<Outcome | null>(null);
	const images = useGameImages();
	const steam = base.source_kind === "steam";
	const listHint = base.text_origins ? `Separated by commas. ${SOURCE_RETURNS}` : "Separated by commas";
	const set = (patch: Partial<Draft>) => setDraft((previous) => ({ ...previous, ...patch }));

	const changes = changesOf(base, draft);
	const dirty = Object.keys(changes).length > 0 || images.any;
	const nameError = draft.name.trim() === "" ? "Enter a name" : undefined;
	const slugError = draft.slug.trim() === "" ? "Enter a slug" : undefined;
	const appError = steam && draft.appId !== "" && numberOrNull(draft.appId) === null ? "Enter a numeric Steam app id" : undefined;
	const serverAppError = steam && draft.serverAppId !== "" && numberOrNull(draft.serverAppId) === null ? "Enter a numeric Steam app id" : undefined;
	const noSystem = !draft.linux && !draft.windows;
	const invalid = Boolean(nameError || slugError || appError || serverAppError || noSystem);

	const apply = (answer: Game) => {
		setBase(answer);
		client.setQueryData(queryKeys.catalog.game(game.id), answer);
		for (const queryKey of [queryKeys.catalog.games(), queryKeys.dashboard.games(), queryKeys.wizard.games(), queryKeys.servers.game(game.id)]) {
			void client.invalidateQueries({ queryKey });
		}
	};

	const close = () => {
		setDiscarding(false);
		setOpen(false);
	};

	const save = useMutation({
		mutationFn: async (): Promise<Outcome> => {
			const result: Outcome = { warnings: [], failed: [], saved: false };
			if (Object.keys(changes).length > 0) {
				const answer = await gamesApi.patch(game.id, changes);
				result.warnings = answer.image_warnings;
				result.saved = true;
				apply(answer);
				setDraft(draftOf(answer));
			}
			// An upload after the other fields: of a link and a file, the last one sent wins
			for (const kind of IMAGE_KINDS) {
				const chosen = images.chosen[kind];
				if (!chosen) {
					continue;
				}
				try {
					apply(await gamesApi.uploadImage(game.id, kind, chosen.file));
					images.drop(kind);
					result.saved = true;
				} catch (error) {
					images.setError(kind, imageError(error));
					result.failed.push(kind);
				}
			}
			return result;
		},
		onSuccess: (result) => {
			if (result.warnings.length === 0 && result.failed.length === 0) {
				close();
			} else {
				setOutcome(result);
			}
		},
		onError: (error) => {
			if (error instanceof ApiError && error.code === "game_system_in_use") {
				setSystemError(error.message);
			} else {
				setServerError(describeError(error).message);
			}
		},
	});

	const reset = useMutation({
		mutationFn: (kind: GameArtKind) => gamesApi.resetImage(game.id, kind),
		onMutate: (kind) => images.setError(kind, undefined),
		onSuccess: (answer, kind) => {
			apply(answer);
			set({ [LINK_FIELD[kind]]: answer[STORED_LINK[kind]] });
			setOutcome(null);
		},
		onError: (error, kind) => images.setError(kind, imageError(error)),
	});
	const busy = save.isPending || reset.isPending;

	return (
		<>
			<Dialog
				open={open}
				onOpenChange={(next) => {
					if (next) {
						setBase(game);
						setDraft(draftOf(game));
						setServerError(null);
						setSystemError(null);
						setOutcome(null);
						images.reset();
						setOpen(true);
					} else if (busy) {
						return;
					} else if (dirty) {
						setDiscarding(true);
					} else {
						close();
					}
				}}
				trigger={trigger}
				title="Edit game"
				description="Changes apply to the catalog entry; servers keep running."
				size="lg"
			>
				<form
					onSubmit={(event) => {
						event.preventDefault();
						if (!invalid && dirty && !busy) {
							setServerError(null);
							setSystemError(null);
							setOutcome(null);
							save.mutate();
						}
					}}
				>
					<Stack>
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
						<TextArea
							label="Description"
							maxLength={4000}
							rows={3}
							value={draft.description}
							hint={base.text_origins ? SOURCE_RETURNS : undefined}
							onChange={(e) => set({ description: e.target.value })}
						/>
						<TextField
							label="Store page"
							type="url"
							value={draft.storeUrl}
							hint="https only; empty removes it"
							onChange={(e) => set({ storeUrl: e.target.value })}
						/>
						<div className={classes.images}>
							{IMAGE_KINDS.map((kind) => (
								<GameImageField
									key={kind}
									kind={kind}
									gameName={base.name}
									image={base[IMAGE[kind]]}
									storedLink={base[STORED_LINK[kind]]}
									link={draft[LINK_FIELD[kind]]}
									chosen={images.chosen[kind] ?? null}
									error={images.errors[kind] ?? null}
									busy={busy}
									resetting={reset.isPending && reset.variables === kind}
									onLinkChange={(link) => set({ [LINK_FIELD[kind]]: link })}
									onChoose={(file) => {
										setOutcome(null);
										if (file === null) {
											images.drop(kind);
										} else if (images.choose(kind, file)) {
											// No link is sent for a kind that gets a file
											set({ [LINK_FIELD[kind]]: base[STORED_LINK[kind]] });
										}
									}}
									onReset={() => reset.mutate(kind)}
								/>
							))}
						</div>
						<TextField label="Developers" value={draft.developers} hint={listHint} onChange={(e) => set({ developers: e.target.value })} />
						<TextField label="Publishers" value={draft.publishers} hint={listHint} onChange={(e) => set({ publishers: e.target.value })} />
						<TextField label="Genres" value={draft.genres} hint={listHint} onChange={(e) => set({ genres: e.target.value })} />
						<SystemsField
							linux={draft.linux}
							windows={draft.windows}
							onChange={(systems) => {
								setSystemError(null);
								set(systems);
							}}
							error={noSystem ? SYSTEM_REQUIRED : (systemError ?? undefined)}
						/>
						{serverError ? <Alert tone="error">{serverError}</Alert> : null}
						{outcome?.warnings.map((warning) => (
							<Alert key={warning.kind} tone="warning" title={`Saved, but the ${warning.kind} link could not be fetched`}>
								{warning.message}. The server tries again later.
							</Alert>
						))}
						{outcome && outcome.failed.length > 0 ? (
							<Alert tone="error">
								{outcome.saved ? "Your other changes are saved. " : ""}
								Not uploaded: {outcome.failed.map((kind) => IMAGE_LABEL[kind].toLowerCase()).join(" and ")}. Choose Save to try again.
							</Alert>
						) : null}
						<Stack direction="row" gap="sm">
							<Button type="submit" variant="filled" pending={save.isPending} disabled={invalid || !dirty || reset.isPending}>
								Save
							</Button>
							<Button intent="neutral" disabled={busy} onClick={close}>
								{outcome && !dirty ? "Close" : "Cancel"}
							</Button>
						</Stack>
					</Stack>
				</form>
			</Dialog>
			<AlertDialog
				open={discarding}
				onOpenChange={setDiscarding}
				title="Discard unsaved changes?"
				description="The changes to this game, including a chosen image file, were not saved."
				cancelLabel="Keep editing"
				actionLabel="Discard"
				actionIntent="error"
				onAction={close}
			/>
			<UnsavedGuard dirty={open && dirty} />
		</>
	);
}
