import { cx } from "./cx";
import classes from "./Skeleton.module.css";

export interface SkeletonProps {
	shape?: "text" | "block" | "circle";
	className?: string;
}

/** Decorative loading placeholder; pair it with a labelled live region where the wait matters. */
export function Skeleton({ shape = "text", className }: SkeletonProps) {
	return <span className={cx(classes.skeleton, classes[shape], className)} aria-hidden="true" />;
}
