import { useState } from "react";
import { ApiError } from "@/lib/api/errors";

/** Who is looking at the page: the global part of the session permission summary. */
export interface Viewer {
	userId: string;
	admin: boolean;
	verbs: readonly string[];
}

export interface ServerAccess {
	/**
	 * Whether the control should be offered. Admins, the owner and holders of a global verb are known to be allowed; for
	 * everyone else the session cannot tell (grants on this one server are not part of it), so the control stays available
	 * until the server answers 403 for that verb.
	 */
	can: (verb: string) => boolean;
	/** Why a control is off. */
	reason: (verb: string) => string;
	/** Reports an action error; a 403 switches the verb off. */
	report: (verb: string, error: unknown) => void;
}

export const VERBS = {
	start: "server.start",
	stop: "server.stop",
	edit: "server.edit",
	delete: "server.delete",
	consoleRead: "server.console.read",
	consoleWrite: "server.console.write",
	filesRead: "server.files.read",
	filesWrite: "server.files.write",
	backup: "server.backup",
	permissions: "server.permissions",
} as const;

export function viewerOf(session: { user: { id: string }; permissions: { admin: boolean; verbs: string[] } }): Viewer {
	return { userId: session.user.id, admin: session.permissions.admin, verbs: session.permissions.verbs };
}

/** Permission-aware controls for one server; see `ServerAccess.can`. */
export function useServerAccess(viewer: Viewer, ownerId: string | null | undefined): ServerAccess {
	const [denied, setDenied] = useState<ReadonlySet<string>>(new Set());
	const privileged = viewer.admin || (ownerId !== null && ownerId !== undefined && ownerId === viewer.userId);
	return {
		can: (verb) => privileged || viewer.verbs.includes(verb) || !denied.has(verb),
		reason: (verb) => `You do not have the ${verb} permission on this server`,
		report: (verb, error) => {
			if (error instanceof ApiError && error.status === 403 && !privileged) {
				setDenied((previous) => new Set(previous).add(verb));
			}
		},
	};
}
