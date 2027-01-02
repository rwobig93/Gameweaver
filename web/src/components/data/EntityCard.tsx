import type { ReactNode } from "react";
import { cx } from "@/components/ui/cx";
import classes from "./EntityCard.module.css";

export interface EntityCardProps {
	/** Usually a link to the entity. */
	title: ReactNode;
	/** Heading level of the title. */
	level?: 2 | 3 | 4;
	subtitle?: ReactNode;
	/** A `StatusBadge` or `Badge`. */
	status?: ReactNode;
	/** Cover image or other artwork; it gets its own area above the text. */
	media?: ReactNode;
	actions?: ReactNode;
	/** The status halo around the card. */
	alertState?: "running" | "warning" | "error" | undefined;
	/** In service without a status halo, like an online host; in Gamer Mode it looks like a running card. */
	active?: boolean;
	/** Highlights the card, for example an unread notification. */
	selected?: boolean;
	/** Gauges, facts or a message between the title and the actions. */
	children?: ReactNode;
}

const EFFECTS = { running: "border-status-success border-rainbow-glow", warning: "border-pulse-warning", error: "border-status-error" } as const;

/** A card for one server, host or channel: artwork, title with status, details and actions. */
export function EntityCard({ title, level = 3, subtitle, status, media, actions, alertState, active = false, selected = false, children }: EntityCardProps) {
	const Heading = `h${level}` as const;
	const lively = alertState === "running" || (active && !alertState);
	const effect = alertState ? EFFECTS[alertState] : lively ? "border-rainbow-glow" : undefined;
	return (
		<div className={cx(classes.wrap, effect)} data-running={lively || undefined}>
			<article className={cx(classes.card, selected ? classes.selected : undefined)}>
				{media ? <div className={classes.media}>{media}</div> : null}
				<div className={classes.body}>
					<div className={classes.head}>
						<Heading className={classes.title}>
							<span className={lively ? "rainbow-text" : undefined}>{title}</span>
						</Heading>
						{status}
					</div>
					{subtitle ? <div className={classes.subtitle}>{subtitle}</div> : null}
					{children}
					{actions ? <div className={classes.actions}>{actions}</div> : null}
				</div>
			</article>
		</div>
	);
}
