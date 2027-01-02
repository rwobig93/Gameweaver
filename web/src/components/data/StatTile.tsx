import type { ReactNode } from "react";
import { cx } from "@/components/ui/cx";
import classes from "./StatTile.module.css";

export interface StatTileProps {
	label: string;
	value: ReactNode;
	detail?: ReactNode;
	/** Colors the value; the label and detail have to say the same in words. */
	tone?: "neutral" | "success" | "warning" | "error" | "info";
}

/** One headline figure; it is not interactive. */
export function StatTile({ label, value, detail, tone = "neutral" }: StatTileProps) {
	return (
		<div className={cx(classes.tile, classes[tone], "border-rainbow")}>
			<span className={classes.value}>{value}</span>
			<span className={classes.label}>{label}</span>
			{detail ? <span className={classes.detail}>{detail}</span> : null}
		</div>
	);
}
