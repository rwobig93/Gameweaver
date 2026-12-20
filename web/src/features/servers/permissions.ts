import { useState } from "react";
import { ApiError } from "@/lib/api/errors";

/** Who is looking at the page: the global part of the session permission summary. */
export interface Viewer {
	userId: string;
	admin: boolean;
	verbs: readonly string[];
}

/** What the server says the viewer may do on one server: `GET /api/v1/servers/{id}/permissions`. */
export interface PermissionSummary {
	owner: boolean;
	admin: boolean;
	verbs: readonly string[];
}

export interface ServerAccess {
	/**
	 * Whether the control should be offered. With the server's permission summary this is exact. Without it (the summary
	 * could not be read), admins, the owner and holders of a global verb are known to be allowed, and for everyone else
	 * the control stays available until the server answers 403 for that verb.
	 */
	can: (verb: string) => boolean;
	/** The control is known to be refused, so it is not rendered at all; false while only a 403 told so. */
	hidden: (verb: string) => boolean;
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

/**
 * Permission-aware controls for one server; see `ServerAccess.can`. `summary` is the server's answer: `undefined` while it
 * is loading (only what the session already proves is offered), `null` when it could not be read.
 */
export function useServerAccess(viewer: Viewer, ownerId: string | null | undefined, summary?: PermissionSummary | null): ServerAccess {
	const [denied, setDenied] = useState<ReadonlySet<string>>(new Set());
	const privileged = viewer.admin || (ownerId !== null && ownerId !== undefined && ownerId === viewer.userId);
	const proven = (verb: string): boolean => privileged || viewer.verbs.includes(verb);
	const can = (verb: string): boolean => {
		if (summary) {
			return summary.admin || summary.verbs.includes(verb);
		}
		return summary === undefined ? proven(verb) : proven(verb) || !denied.has(verb);
	};
	return {
		can,
		hidden: (verb) => summary !== null && !can(verb),
		reason: (verb) => `You do not have the ${verb} permission on this server`,
		report: (verb, error) => {
			if (error instanceof ApiError && error.status === 403 && !privileged) {
				setDenied((previous) => new Set(previous).add(verb));
			}
		},
	};
}
