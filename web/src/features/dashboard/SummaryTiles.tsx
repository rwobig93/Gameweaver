import { CardGrid, StatTile, type StatTileProps } from "@/components/data";
import type { DashboardSummary } from "./api";
import classes from "./Dashboard.module.css";

function tiles(summary: DashboardSummary): StatTileProps[] {
	const { servers, hosts } = summary;
	return [
		{ label: "Running servers", value: servers.running, detail: `of ${servers.total}`, tone: "success" },
		{ label: "Stopped servers", value: servers.stopped, detail: `of ${servers.total}`, tone: "neutral" },
		{
			label: "Crashed servers",
			value: servers.crashed,
			detail: servers.crashed > 0 ? "needs attention" : "none",
			tone: servers.crashed > 0 ? "error" : "neutral",
		},
		{ label: "Updating servers", value: servers.updating, detail: "installing or updating", tone: "info" },
		{ label: "Hosts online", value: hosts.online, detail: `of ${hosts.total}`, tone: "success" },
		{ label: "Hosts offline", value: hosts.offline, detail: hosts.offline > 0 ? "needs attention" : "none", tone: hosts.offline > 0 ? "error" : "neutral" },
		{ label: "Running activities", value: summary.running_activities, detail: "queued or in progress", tone: "info" },
		{
			label: "Failed activities",
			value: summary.failed_activities_24h,
			detail: "in the last 24 hours",
			tone: summary.failed_activities_24h > 0 ? "error" : "neutral",
		},
	];
}

/** Aggregate counts; every tile carries a text label and detail, so colour is never the only signal. */
export function SummaryTiles({ summary }: { summary: DashboardSummary }) {
	return (
		<CardGrid size="tile" className={classes.tiles} aria-label="Summary">
			{tiles(summary).map((tile) => (
				<StatTile key={tile.label} {...tile} />
			))}
		</CardGrid>
	);
}
