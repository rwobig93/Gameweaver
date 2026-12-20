import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { MdNotifications, MdNotificationsNone } from "react-icons/md";
import { Badge, Button, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type WatchKind, watchApi } from "./watchApi";

export interface WatchToggleProps {
	kind: WatchKind;
	id: string;
	/** Name used in the accessible label, such as the server's name. */
	name: string;
}

/** Watch / Watching toggle for who hears about a server's or host's events; owners are always told and cannot change it. */
export function WatchToggle({ kind, id, name }: WatchToggleProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const key = queryKeys.watch.state(kind, id);
	const state = useQuery({ queryKey: key, queryFn: () => watchApi.get(kind, id) });
	const change = useMutation({
		mutationFn: (next: boolean) => watchApi.set(kind, id, next),
		onSuccess: (next) => client.setQueryData(key, next),
		onError: (error) => {
			const described = describeError(error);
			toast({
				title: "Could not change the watch",
				description: described.message,
				tone: "error",
				...(described.requestId ? { copyText: described.requestId } : {}),
			});
		},
	});

	if (!state.data) {
		return null;
	}
	if (state.data.owner) {
		return <Badge tone="info">Owner - always notified</Badge>;
	}
	const watching = state.data.watching;
	return (
		<Button
			intent="secondary"
			aria-pressed={watching}
			aria-label={`${watching ? "Stop watching" : "Watch"} ${name}`}
			startIcon={watching ? <MdNotifications aria-hidden="true" /> : <MdNotificationsNone aria-hidden="true" />}
			pending={change.isPending}
			onClick={() => change.mutate(!watching)}
		>
			{watching ? "Watching" : "Watch"}
		</Button>
	);
}
