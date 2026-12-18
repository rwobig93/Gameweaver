import { cx } from "../ui/cx";
import classes from "./StatusBadge.module.css";
import { type StatusState, statusDefinition } from "./status";

export interface StatusBadgeProps {
	state: StatusState | (string & {});
	className?: string;
}

/** The one status vocabulary component: icon, text label and colour, so colour is never the only signal. */
export function StatusBadge({ state, className }: StatusBadgeProps) {
	const definition = statusDefinition(state);
	const Icon = definition.icon;
	return (
		<span className={cx(classes.badge, classes[definition.tone], definition.effect, className)} data-state={state}>
			<Icon aria-hidden className={cx(classes.icon, definition.busy ? classes.busy : undefined)} />
			{definition.label}
		</span>
	);
}
