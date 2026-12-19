import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useToast } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { type LifecycleAction, serversApi } from "./api";
import { useFailureToast } from "./notify";
import { type ServerAccess, VERBS } from "./permissions";

const DONE: Record<LifecycleAction, string> = {
	start: "Start requested",
	stop: "Stop requested",
	restart: "Restart requested",
	kill: "Kill sent",
};

export function verbOf(action: LifecycleAction): string {
	return action === "start" ? VERBS.start : VERBS.stop;
}

/** The lifecycle mutation of one server; `pending` names the action in flight. */
export function useServerActions(serverId: string, access: ServerAccess) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const mutation = useMutation({
		mutationFn: (action: LifecycleAction) => serversApi.act(serverId, action),
		onSuccess: (_, action) => {
			toast({ title: DONE[action], tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.activity(serverId) });
		},
		onError: (error, action) => {
			access.report(verbOf(action), error);
			fail(`Could not ${action} the server`, error);
		},
	});
	return {
		act: (action: LifecycleAction) => mutation.mutate(action),
		pending: mutation.isPending ? mutation.variables : null,
	};
}
