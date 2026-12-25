import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { MdRefresh } from "react-icons/md";
import { StatusBadge } from "@/components/status";
import { Alert, Button, Text } from "@/components/ui";
import { type AttentionItem, dashboardApi } from "./api";
import classes from "./Dashboard.module.css";
import { attentionReason, serverStatus } from "./format";
import { refreshDashboard } from "./refresh";

function badgeState(item: AttentionItem): string {
	return item.entity_kind === "server" && item.kind === "server_crashed" ? serverStatus(item.status) : item.status === "failed" ? "error" : item.status;
}

function RestartButton({ item }: { item: AttentionItem }) {
	const client = useQueryClient();
	const restart = useMutation({
		mutationFn: () => dashboardApi.act(item.entity_id, "restart"),
		onSettled: () => refreshDashboard(client),
	});
	return (
		<Button
			intent="warning"
			startIcon={<MdRefresh aria-hidden="true" />}
			pending={restart.isPending}
			onClick={() => restart.mutate()}
			aria-label={`Restart ${item.name}`}
		>
			Restart
		</Button>
	);
}

/** Crashed servers, offline hosts, recent failures and updates, each with a reason and one action. */
export function AttentionList({ items }: { items: readonly AttentionItem[] }) {
	if (items.length === 0) {
		return <Alert tone="success">Nothing needs attention</Alert>;
	}
	return (
		<ul className={classes.attention} aria-label="Needs attention">
			{items.map((item) => (
				<li key={`${item.kind}:${item.entity_kind}:${item.entity_id}:${item.at ?? ""}`} className={classes.attentionItem}>
					<StatusBadge state={badgeState(item)} />
					<div className={classes.attentionText}>
						<span className={classes.attentionName}>{item.name || item.entity_id}</span>
						<Text as="span" tone="muted" size="sm">
							{attentionReason(item.reason)}
						</Text>
					</div>
					<div className={classes.attentionActions}>
						{item.kind === "server_crashed" ? <RestartButton item={item} /> : null}
						<Button asChild intent="neutral">
							{item.entity_kind === "server" ? (
								<Link to="/servers/$serverId" params={{ serverId: item.entity_id }}>
									View<span className="gw-sr-only"> {item.name}</span>
								</Link>
							) : (
								<Link to="/hosts/$hostId" params={{ hostId: item.entity_id }}>
									View<span className="gw-sr-only"> {item.name}</span>
								</Link>
							)}
						</Button>
					</div>
				</li>
			))}
		</ul>
	);
}
