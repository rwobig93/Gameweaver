import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { MdCheckCircle, MdRefresh } from "react-icons/md";
import { StatusBadge } from "@/components/status";
import { Button } from "@/components/ui";
import { type AttentionItem, dashboardApi } from "./api";
import classes from "./Dashboard.module.css";
import { serverStatus } from "./format";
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
			variant="filled"
			startIcon={<MdRefresh aria-hidden="true" />}
			pending={restart.isPending}
			onClick={() => restart.mutate()}
			aria-label={`Restart ${item.name}`}
		>
			Restart
		</Button>
	);
}

/** Crashed servers, offline hosts, recent failures and updates, each with a reason and one primary action. */
export function AttentionList({ items }: { items: readonly AttentionItem[] }) {
	if (items.length === 0) {
		return (
			<p className={classes.allGood} role="status">
				<MdCheckCircle aria-hidden="true" /> Nothing needs attention
			</p>
		);
	}
	return (
		<ul className={classes.attention} aria-label="Needs attention">
			{items.map((item) => (
				<li key={`${item.kind}:${item.entity_kind}:${item.entity_id}:${item.at ?? ""}`} className={classes.attentionItem}>
					<StatusBadge state={badgeState(item)} />
					<div className={classes.attentionText}>
						<span className={classes.attentionName}>{item.name || item.entity_id}</span>
						<span className={classes.attentionReason}>{item.reason}</span>
					</div>
					<div className={classes.attentionActions}>
						{item.kind === "server_crashed" ? <RestartButton item={item} /> : null}
						{item.entity_kind === "server" ? (
							<Link to="/servers/$serverId" params={{ serverId: item.entity_id }} className={classes.viewLink}>
								View<span className={classes.srOnly}> {item.name}</span>
							</Link>
						) : (
							<Link to="/hosts/$hostId" params={{ hostId: item.entity_id }} className={classes.viewLink}>
								View<span className={classes.srOnly}> {item.name}</span>
							</Link>
						)}
					</div>
				</li>
			))}
		</ul>
	);
}
