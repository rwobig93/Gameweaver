import { Link } from "@tanstack/react-router";
import { CardGrid, StatTile, type StatTileProps } from "@/components/data";
import type { DashboardSummary } from "./api";

/** The lists behind the tiles, filtered so that they hold exactly what the tile counts. */
function serverList(state: string): StatTileProps["link"] {
	return { element: <Link to="/servers" search={{ state }} />, destination: "show these servers" };
}

function hostList(status: string): StatTileProps["link"] {
	return { element: <Link to="/hosts" search={{ status }} />, destination: "show these hosts" };
}

function activityList(search: { state: string; since?: string }): StatTileProps["link"] {
	return { element: <Link to="/activity" search={search} />, destination: "show these activities" };
}

function tiles(summary: DashboardSummary): StatTileProps[] {
	const { servers, hosts } = summary;
	return [
		{ label: "Running servers", value: servers.running, detail: `of ${servers.total}`, tone: "success", link: serverList("running") },
		{ label: "Stopped servers", value: servers.stopped, detail: `of ${servers.total}`, tone: "neutral", link: serverList("stopped") },
		{
			label: "Crashed servers",
			link: serverList("crashed,failed"),
			value: servers.crashed,
			detail: servers.crashed > 0 ? "needs attention" : "none",
			tone: servers.crashed > 0 ? "error" : "neutral",
		},
		{ label: "Updating servers", value: servers.updating, detail: "installing or updating", tone: "info", link: serverList("installing,updating") },
		{ label: "Hosts online", value: hosts.online, detail: `of ${hosts.total}`, tone: "success", link: hostList("online") },
		{
			label: "Hosts offline",
			value: hosts.offline,
			detail: hosts.offline > 0 ? "needs attention" : "none",
			tone: hosts.offline > 0 ? "error" : "neutral",
			link: hostList("offline"),
		},
		{
			label: "Running activities",
			value: summary.running_activities,
			detail: "queued or in progress",
			tone: "info",
			link: activityList({ state: "open" }),
		},
		{
			label: "Failed activities",
			link: activityList({ state: "failed", since: "24h" }),
			value: summary.failed_activities_24h,
			detail: "in the last 24 hours",
			tone: summary.failed_activities_24h > 0 ? "error" : "neutral",
		},
	];
}

/** Aggregate counts; every tile carries a text label and detail, so color is never the only signal. */
export function SummaryTiles({ summary }: { summary: DashboardSummary }) {
	return (
		<CardGrid size="tile" columns={4} aria-label="Summary">
			{tiles(summary).map((tile) => (
				<StatTile key={tile.label} {...tile} />
			))}
		</CardGrid>
	);
}
