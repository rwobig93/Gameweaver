import { useRouteContext } from "@tanstack/react-router";
import type { Session } from "./session";

/**
 * Whether the signed-in account holds a global permission, for controls the server would refuse otherwise. Nothing is
 * allowed outside a signed-in route.
 */
export function useCan(): (verb: string) => boolean {
	const { session } = useRouteContext({ strict: false }) as { session?: Session };
	return (verb) => Boolean(session && (session.permissions.admin || session.permissions.verbs.includes(verb)));
}
