import { SimpleTable } from "@/components/data";
import { Badge, EmptyState } from "@/components/ui";
import { formatDateTime } from "@/lib/format/dateTime";
import type { GameVersion } from "./api";

export interface VersionTableProps {
	versions: GameVersion[];
}

const SOURCES: Record<string, string> = { steam: "Steam", manual_url: "Version check", manual_upload: "Upload", manual: "Manual" };

/** Known versions of a game, newest first as the server sends them, with the current one marked. */
export function VersionTable({ versions }: VersionTableProps) {
	return (
		<SimpleTable
			caption="Versions of this game"
			empty={<EmptyState level={3} title="No versions yet" description="Versions appear after the first check or upload." />}
			rows={versions}
			rowKey={(version) => version.id}
			columns={[
				{
					id: "version",
					header: "Version",
					primary: true,
					cell: (version) => (
						<>
							{version.version} {version.is_current ? <Badge tone="success">Current</Badge> : null}
						</>
					),
				},
				{ id: "source", header: "Source", cell: (version) => SOURCES[version.source] ?? version.source },
				{ id: "detected", header: "Detected", cell: (version) => formatDateTime(version.detected_at) },
				{ id: "notes", header: "Notes", cell: (version) => version.notes },
			]}
		/>
	);
}
