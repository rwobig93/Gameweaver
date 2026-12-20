import { Badge, EmptyState } from "@/components/ui";
import { formatDateTime } from "@/lib/format/dateTime";
import type { GameVersion } from "./api";
import classes from "./Games.module.css";

export interface VersionTableProps {
	versions: GameVersion[];
}

const SOURCES: Record<string, string> = { steam: "Steam", manual_url: "Version check", manual_upload: "Upload", manual: "Manual" };

/** Known versions of a game, newest first as the server sends them, with the current one marked. */
export function VersionTable({ versions }: VersionTableProps) {
	if (versions.length === 0) {
		return <EmptyState title="No versions yet" description="Versions appear after the first check or upload." />;
	}
	return (
		<div className={classes.tableWrap}>
			<table className={classes.table}>
				<caption className="gw-sr-only">Versions of this game</caption>
				<thead>
					<tr>
						<th scope="col">Version</th>
						<th scope="col">Source</th>
						<th scope="col">Detected</th>
						<th scope="col">Notes</th>
					</tr>
				</thead>
				<tbody>
					{versions.map((version) => (
						<tr key={version.id}>
							<th scope="row">
								{version.version} {version.is_current ? <Badge tone="success">Current</Badge> : null}
							</th>
							<td>{SOURCES[version.source] ?? version.source}</td>
							<td>{formatDateTime(version.detected_at)}</td>
							<td>{version.notes}</td>
						</tr>
					))}
				</tbody>
			</table>
		</div>
	);
}
