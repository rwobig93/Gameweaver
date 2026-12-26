import { useRef, useState } from "react";
import type { GameArtKind } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { ApiError } from "@/lib/api/errors";
import { type ChosenImage, IMAGE_MAX_BYTES } from "./GameImageField";

export const IMAGE_KINDS: readonly GameArtKind[] = ["cover", "header"];

type PerKind<T> = Partial<Record<GameArtKind, T>>;

/** The answers without a readable message get one of their own. */
export function imageError(error: unknown): string {
	if (error instanceof ApiError && error.status === 413) {
		return "The file is too large. Choose an image of at most 8 MiB";
	}
	if (error instanceof ApiError && error.status === 408) {
		return "The upload took too long. Check the connection and try again";
	}
	return describeError(error).message;
}

/** The files picked for upload, kept until the form is saved, and what went wrong with each. */
export function useGameImages() {
	const [chosen, setChosen] = useState<PerKind<ChosenImage>>({});
	const [errors, setErrors] = useState<PerKind<string>>({});
	const latest = useRef<PerKind<File>>({});

	const setError = (kind: GameArtKind, message: string | undefined) => setErrors((previous) => ({ ...previous, [kind]: message }));

	const drop = (kind: GameArtKind) => {
		delete latest.current[kind];
		setChosen((previous) => ({ ...previous, [kind]: undefined }));
		setError(kind, undefined);
	};

	/** Returns false when the file cannot be sent. */
	const choose = (kind: GameArtKind, file: File): boolean => {
		if (file.size > IMAGE_MAX_BYTES) {
			drop(kind);
			setError(kind, "The file is too large. Choose an image of at most 8 MiB");
			return false;
		}
		latest.current[kind] = file;
		setChosen((previous) => ({ ...previous, [kind]: { file, preview: null } }));
		setError(kind, undefined);
		const reader = new FileReader();
		reader.onload = () => {
			// A later choice must not get the preview of an earlier file
			if (latest.current[kind] === file && typeof reader.result === "string") {
				setChosen((previous) => ({ ...previous, [kind]: { file, preview: reader.result as string } }));
			}
		};
		reader.readAsDataURL(file);
		return true;
	};

	const reset = () => {
		latest.current = {};
		setChosen({});
		setErrors({});
	};

	return { chosen, errors, choose, drop, setError, reset, any: IMAGE_KINDS.some((kind) => chosen[kind]) };
}
