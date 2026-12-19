import type { DashboardSummary } from "./api";
import classes from "./Dashboard.module.css";

interface Tile {
	label: string;
	value: number;
	detail: string;
	tone: "neutral" | "success" | "error" | "info";
}

function tiles(summary: DashboardSummary): Tile[] {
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
		<ul className={classes.tiles} aria-label="Summary">
			{tiles(summary).map((tile) => (
				<li key={tile.label} className={`${classes.tile} ${classes[tile.tone] ?? ""} number-display-lift`}>
					<span className={classes.tileValue}>{tile.value}</span>
					<span className={classes.tileLabel}>{tile.label}</span>
					<span className={classes.tileDetail}>{tile.detail}</span>
				</li>
			))}
		</ul>
	);
}
