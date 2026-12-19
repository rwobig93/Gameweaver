import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useToast } from "@/components/ui";
import { DefinitionEdit, type Overlay } from "@/features/profiles/definition";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { type Server, type ServerChanges, serversApi } from "./api";
import { useFailureToast } from "./notify";
import { type ServerAccess, VERBS } from "./permissions";

export interface DraftFields {
	name: string;
	isPrivate: boolean;
	maxPlayers: string;
	memoryMin: string;
	memoryMax: string;
}

function fieldsOf(server: Server): DraftFields {
	return {
		name: server.name,
		isPrivate: server.is_private,
		maxPlayers: server.max_players === null ? "" : String(server.max_players),
		memoryMin: server.memory_min_mb === null ? "" : String(server.memory_min_mb),
		memoryMax: server.memory_max_mb === null ? "" : String(server.memory_max_mb),
	};
}

/** Empty clears the limit; anything that is not a whole number is reported through `error`. */
function limit(text: string): { value: number | null; error: boolean } {
	const trimmed = text.trim();
	if (trimmed === "") {
		return { value: null, error: false };
	}
	return /^\d{1,9}$/.test(trimmed) ? { value: Number(trimmed), error: false } : { value: null, error: true };
}

export interface ServerDraft {
	editing: boolean;
	dirty: boolean;
	fields: DraftFields;
	/** Field names whose text cannot be saved. */
	invalid: ReadonlySet<keyof DraftFields>;
	overlay: Overlay | null;
	/** The override overlay could not be read, so configuration values stay read-only. */
	overlayUnavailable: boolean;
	saving: boolean;
	edit: () => void;
	cancel: () => void;
	setField: <K extends keyof DraftFields>(key: K, value: DraftFields[K]) => void;
	setOverlay: (overlay: Overlay) => void;
	save: () => void;
}

/** Edit mode of a server: field and override drafts, dirty tracking and a version-checked save. */
export function useServerDraft(server: Server | undefined, access: ServerAccess): ServerDraft {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [editing, setEditing] = useState(false);
	const [edited, setEdited] = useState<DraftFields | null>(null);
	const [overlay, setOverlayState] = useState<Overlay | null>(null);
	const profileId = server?.override_profile_id ?? "";
	const stored = useQuery({
		queryKey: queryKeys.servers.override(profileId),
		queryFn: () => serversApi.overrideDocument(profileId),
		enabled: editing && profileId !== "",
		retry: false,
	});
	const base = server ? fieldsOf(server) : { name: "", isPrivate: false, maxPlayers: "", memoryMin: "", memoryMax: "" };
	const fields = edited ?? base;
	const storedOverlay = DefinitionEdit.asOverlay(stored.data);
	const fieldsDirty = edited !== null && JSON.stringify(edited) !== JSON.stringify(base);
	const overlayDirty = overlay !== null && JSON.stringify(overlay) !== JSON.stringify(storedOverlay);

	const invalid = new Set<keyof DraftFields>();
	const players = limit(fields.maxPlayers);
	const min = limit(fields.memoryMin);
	const max = limit(fields.memoryMax);
	if (players.error) {
		invalid.add("maxPlayers");
	}
	if (min.error) {
		invalid.add("memoryMin");
	}
	if (max.error) {
		invalid.add("memoryMax");
	}
	if (fields.name.trim() === "") {
		invalid.add("name");
	}

	const reset = (): void => {
		setEditing(false);
		setEdited(null);
		setOverlayState(null);
	};

	const mutation = useMutation({
		mutationFn: async () => {
			if (!server) {
				return;
			}
			const changes: ServerChanges = {};
			if (fields.name.trim() !== server.name) {
				changes.name = fields.name.trim();
			}
			if (fields.isPrivate !== server.is_private) {
				changes.is_private = fields.isPrivate;
			}
			if (players.value !== server.max_players) {
				changes.max_players = players.value;
			}
			if (min.value !== server.memory_min_mb) {
				changes.memory_min_mb = min.value;
			}
			if (max.value !== server.memory_max_mb) {
				changes.memory_max_mb = max.value;
			}
			if (overlayDirty) {
				changes.override = overlay;
			}
			if (Object.keys(changes).length === 0) {
				return;
			}
			const saved = await serversApi.patch(server, changes);
			client.setQueryData(queryKeys.servers.detail(server.id), saved);
		},
		onSuccess: () => {
			void client.invalidateQueries({ queryKey: queryKeys.servers.config(server?.id ?? "") });
			void client.invalidateQueries({ queryKey: queryKeys.servers.override(profileId) });
			void client.invalidateQueries({ queryKey: queryKeys.servers.lists() });
			toast({ title: "Server saved", tone: "success" });
			reset();
		},
		onError: (error) => {
			access.report(VERBS.edit, error);
			if (error instanceof ApiError && error.code === "version_conflict" && server) {
				void client.invalidateQueries({ queryKey: queryKeys.servers.detail(server.id) });
				fail(
					"The server changed since you opened it",
					new ApiError(error.status, error.code, "Your edits are kept. Check the values, then save again.", error.requestId),
				);
				return;
			}
			fail("Could not save the server", error);
		},
	});

	return {
		editing,
		dirty: editing && (fieldsDirty || overlayDirty),
		fields,
		invalid,
		overlay: overlay ?? (editing && stored.isSuccess ? storedOverlay : null),
		overlayUnavailable: editing && stored.isError,
		saving: mutation.isPending,
		edit: () => setEditing(true),
		cancel: reset,
		setField: (key, value) => setEdited({ ...fields, [key]: value }),
		setOverlay: setOverlayState,
		save: () => mutation.mutate(),
	};
}
