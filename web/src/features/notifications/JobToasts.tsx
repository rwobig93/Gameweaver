import { useToast } from "@/components/ui";
import { isLookup } from "@/lib/api/activityKinds";
import { useTopic } from "@/lib/ws/useTopic";

/** Human text of a command kind such as `server_install`. */
export function kindLabel(kind: string): string {
	const text = kind.replaceAll("_", " ");
	return text.charAt(0).toUpperCase() + text.slice(1);
}

/**
 * Toasts when an activity finishes: a short one on success, a persistent one on failure. Lookups are left out, because the
 * page that started one shows its result. The `jobs` topic needs the `jobs.manage` verb, so mount this only for accounts
 * that hold it.
 */
export function JobToasts() {
	const { toast } = useToast();
	useTopic("jobs", (payload) => {
		if (payload.type !== "activity") {
			return;
		}
		const { kind, state, message } = payload.activity;
		if (isLookup(kind)) {
			return;
		}
		if (state === "succeeded") {
			toast({ title: `${kindLabel(kind)} finished`, tone: "success" });
		} else if (state === "failed") {
			toast({ title: `${kindLabel(kind)} failed`, ...(message ? { description: message } : {}), tone: "error" });
		}
	});
	return null;
}
