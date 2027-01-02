import { notFound } from "@tanstack/react-router";
import type { Session } from "@/features/shell/session";

/** True when the account may use the admin section that needs `verb`; `null` means Admin only. */
export function mayUse(permissions: Session["permissions"], verb: string | null): boolean {
	return permissions.admin || (verb !== null && permissions.verbs.includes(verb));
}

/** Route guard: anyone without the verb gets the same 404 as an unknown path, so the page's existence is not revealed. */
export function requireVerb(session: Session, verb: string | null): void {
	if (!mayUse(session.permissions, verb)) {
		throw notFound();
	}
}

/** Route guard for a page that any one of `verbs` opens. */
export function requireAnyVerb(session: Session, verbs: readonly string[]): void {
	if (!verbs.some((verb) => mayUse(session.permissions, verb))) {
		throw notFound();
	}
}
