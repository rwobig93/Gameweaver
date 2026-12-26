import { useId, useRef } from "react";
import { MdUpload } from "react-icons/md";
import { Stack } from "@/components/layout";
import { Button, GameArt, type GameArtKind, Text, TextField } from "@/components/ui";
import type { GameImage } from "./api";
import classes from "./GameImageField.module.css";

export const IMAGE_MAX_BYTES = 8 * 1024 * 1024;
const IMAGE_TYPES = "image/png,image/jpeg,image/webp";

export const IMAGE_LABEL: Record<GameArtKind, string> = { cover: "Cover image", header: "Header image" };

/** A file picked for upload; `preview` is a data address and arrives once the file has been read. */
export interface ChosenImage {
	file: File;
	preview: string | null;
}

export interface GameImageFieldProps {
	kind: GameArtKind;
	gameName: string;
	/** What the server shows now. */
	image: GameImage;
	/** The saved link; empty when none is set. */
	storedLink: string;
	link: string;
	chosen: ChosenImage | null;
	error: string | null;
	/** An upload, a reset or a save is in flight. */
	busy: boolean;
	resetting: boolean;
	onLinkChange: (link: string) => void;
	onChoose: (file: File | null) => void;
	onReset: () => void;
}

function sourceLabel(image: GameImage): string {
	return image.source === "steam" ? "From Steam" : image.source === "custom" ? "Your image" : "No image";
}

/** One image of a game: what shows now and where it comes from, a link or a file to replace it, and the way back. */
export function GameImageField({
	kind,
	gameName,
	image,
	storedLink,
	link,
	chosen,
	error,
	busy,
	resetting,
	onLinkChange,
	onChoose,
	onReset,
}: GameImageFieldProps) {
	const titleId = useId();
	const rulesId = useId();
	const picker = useRef<HTMLInputElement>(null);
	const label = IMAGE_LABEL[kind];
	const custom = image.source === "custom" || storedLink !== "";

	let linkHint = "https only; empty removes it";
	if (chosen) {
		linkHint = "The chosen file replaces the link";
	} else if (image.custom_type === "file") {
		linkHint = "Your uploaded file is used; a link replaces it";
	} else if (storedLink !== "" && image.source !== "custom") {
		linkHint = "The server has no copy of this link yet, so it is not shown";
	}

	return (
		<fieldset className={classes.field} aria-labelledby={titleId}>
			<h3 id={titleId} className={classes.title}>
				{label}
			</h3>
			<div className={kind === "cover" ? classes.cover : classes.header}>
				<GameArt kind={kind} src={chosen ? chosen.preview : image.url} name={`${label} of ${gameName}`} />
			</div>
			<Text size="sm" tone="muted" className={classes.source}>
				{chosen ? `New file ${chosen.file.name}, uploaded when you save` : sourceLabel(image)}
			</Text>
			<TextField
				label={`${label} link`}
				type="url"
				value={link}
				hint={linkHint}
				disabled={chosen !== null}
				onChange={(event) => onLinkChange(event.target.value)}
			/>
			<input
				ref={picker}
				type="file"
				accept={IMAGE_TYPES}
				aria-label={`${label} file`}
				hidden
				onChange={(event) => {
					const file = event.target.files?.[0];
					if (file) {
						onChoose(file);
					}
					// The same file can then be picked again
					event.target.value = "";
				}}
			/>
			<Stack direction="row" gap="sm" className={classes.actions}>
				<Button
					intent="neutral"
					startIcon={<MdUpload aria-hidden="true" />}
					disabled={busy}
					aria-describedby={rulesId}
					onClick={() => picker.current?.click()}
				>
					Upload image
				</Button>
				{chosen ? (
					<Button intent="neutral" disabled={busy} onClick={() => onChoose(null)}>
						Remove chosen file
					</Button>
				) : null}
				{custom && !chosen ? (
					<Button intent="neutral" pending={resetting} disabled={busy} onClick={onReset}>
						Use the Steam image
					</Button>
				) : null}
			</Stack>
			<Text id={rulesId} size="sm" tone="muted">
				PNG, JPEG or WebP, at most 8 MiB, 8192 pixels per side and 16 megapixels
			</Text>
			{error ? (
				<Text size="sm" tone="error" role="alert">
					{error}
				</Text>
			) : null}
		</fieldset>
	);
}
