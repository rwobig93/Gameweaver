import { Text } from "@/components/ui";
import classes from "./Hosts.module.css";

export interface DonutProps {
	label: string;
	/** 0 to 100. */
	value: number;
	detail?: string;
}

const RADIUS = 15.9155;
const CIRCUMFERENCE = 2 * Math.PI * RADIUS;

/** A ring gauge; the value is also given as text so it never relies on the drawing. */
export function Donut({ label, value, detail }: DonutProps) {
	const clamped = Math.min(100, Math.max(0, value));
	return (
		<div className={classes.donut} role="img" aria-label={`${label} ${Math.round(clamped)}%`}>
			<svg className={classes.donutSvg} viewBox="0 0 36 36" aria-hidden="true">
				<circle className={classes.donutTrack} cx="18" cy="18" r={RADIUS} />
				<circle
					className={classes.donutValue}
					cx="18"
					cy="18"
					r={RADIUS}
					strokeDasharray={`${((CIRCUMFERENCE * clamped) / 100).toFixed(2)} ${CIRCUMFERENCE.toFixed(2)}`}
				/>
				<text className={classes.donutText} x="18" y="18" fontSize="8">
					{Math.round(clamped)}%
				</text>
			</svg>
			<span>{label}</span>
			{detail ? (
				<Text as="span" tone="muted" size="sm">
					{detail}
				</Text>
			) : null}
		</div>
	);
}
