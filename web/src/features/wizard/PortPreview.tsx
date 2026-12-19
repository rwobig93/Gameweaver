import type { PortPreviewData } from "./api";
import classes from "./Wizard.module.css";

const ROLE_LABELS = { game: "Game", peer: "Peer", query: "Query", rcon: "RCON" } as const;

export interface PortPreviewProps {
	preview: PortPreviewData | null | undefined;
	loading?: boolean;
}

/** The ports a new server would get on the chosen host. */
export function PortPreview({ preview, loading = false }: PortPreviewProps) {
	if (loading && !preview) {
		return <p className={classes.note}>Checking free ports</p>;
	}
	if (!preview) {
		return <p className={classes.note}>Choose a host to see its ports.</p>;
	}
	switch (preview.state) {
		case "not_needed":
			return <p className={classes.note}>This game needs no ports.</p>;
		case "no_ranges":
			return <p className={classes.note}>The host has no port ranges set, so the server gets no ports until an admin sets them.</p>;
		case "exhausted":
			return (
				<p className={classes.problem} role="alert">
					The host has no free ports for this game.
				</p>
			);
		case "ports":
			return (
				<dl className={classes.summary} aria-label="Ports the server would get">
					{preview.ports.map((port) => (
						<div key={port.role} className={classes.summaryRow}>
							<dt>{ROLE_LABELS[port.role]}</dt>
							<dd>
								{port.port}/{port.transports.join("+")}
							</dd>
						</div>
					))}
				</dl>
			);
		default:
			return null;
	}
}
