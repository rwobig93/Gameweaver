import { cloneElement, type HTMLAttributes, type ReactElement, type ReactNode } from "react";
import { cx } from "@/components/ui/cx";
import classes from "./StatTile.module.css";

export interface StatTileProps {
	label: string;
	value: ReactNode;
	detail?: ReactNode;
	/** Colors the value; the label and detail have to say the same in words. */
	tone?: "neutral" | "success" | "warning" | "error" | "info";
	/** Makes the whole tile a link. */
	link?:
		| {
				/** A link element without content, such as a router `Link`; the tile fills it. */
				element: ReactElement<HTMLAttributes<HTMLElement>>;
				/** Where it goes, in words; it ends the accessible name. */
				destination: string;
		  }
		| undefined;
}

/** One headline figure, optionally a link to what it counts. */
export function StatTile({ label, value, detail, tone = "neutral", link }: StatTileProps) {
	const className = cx(classes.tile, classes[tone], "border-rainbow", link ? classes.link : undefined);
	const content = (
		<>
			{/* The spaces keep the words apart where the text is read as one string; the column layout drops them */}
			<span className={classes.value}>{value}</span> <span className={classes.label}>{label}</span>{" "}
			{detail ? <span className={classes.detail}>{detail}</span> : null}
		</>
	);
	if (!link) {
		return <div className={className}>{content}</div>;
	}
	// Voice control finds a link by the text people see, so the name holds all of it in that order
	const name = [value, label, detail].filter((part) => typeof part === "string" || typeof part === "number").join(" ");
	return cloneElement(link.element, { className, "aria-label": `${name}, ${link.destination}` }, content);
}
