import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { MdRefresh } from "react-icons/md";
import { RowList, RowListItem } from "@/components/layout";
import { StatusBadge } from "@/components/status";
import { Alert, Button, Text } from "@/components/ui";
import { type AttentionItem, dashboardApi } from "./api";
import classes from "./Dashboard.module.css";
import { attentionReason, serverStatus } from "./format";
import { refreshDashboard } from "./refresh";

function badgeState(item: AttentionItem): string {
	return item.entity_kind === "server" && item.kind === "server_crashed" ? serverStatus(item.status) : item.status === "failed" ? "error" : item.status;
}

interface EntityLinkProps {
	item: AttentionItem;
	className?: string | undefined;
	children: ReactNode;
}

/** To the server or host of an issue; a failed activity of a server opens its Activity tab. */
function EntityLink({ item, ...rest }: EntityLinkProps) {
	return item.entity_kind === "server" ? (
		<Link to="/servers/$serverId" params={{ serverId: item.entity_id }} search={item.kind === "activity_failed" ? { tab: "activity" } : {}} {...rest} />
	) : (
		<Link to="/hosts/$hostId" params={{ hostId: item.entity_id }} {...rest} />
	);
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
		<RowList framed aria-label="Needs attention">
			{items.map((item) => (
				<RowListItem
					key={`${item.kind}:${item.entity_kind}:${item.entity_id}:${item.at ?? ""}`}
					status={<StatusBadge state={badgeState(item)} />}
					actions={
						<>
							{item.kind === "server_crashed" ? <RestartButton item={item} /> : null}
							<Button asChild intent="neutral">
								<EntityLink item={item}>
									View<span className="gw-sr-only"> {item.name}</span>
								</EntityLink>
							</Button>
						</>
					}
				>
					<EntityLink item={item} className={classes.attentionName}>
						{item.name || item.entity_id}
					</EntityLink>
					<Text as="span" tone="muted" size="sm">
						{attentionReason(item.reason)}
					</Text>
				</RowListItem>
			))}
		</RowList>
	);
}
