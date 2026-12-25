import { Children, type ComponentPropsWithRef, isValidElement } from "react";
import { cx } from "@/components/ui/cx";
import classes from "./CardGrid.module.css";

export interface CardGridProps extends ComponentPropsWithRef<"ul"> {
	/** Column width: `tile` for figures, `card` for entities, `list` for one per row. */
	size?: "tile" | "card" | "list";
	/** Fixes a tile grid at this many equal columns (two below 900px), so eight figures leave no orphan row. */
	columns?: 4 | undefined;
}

/** A list of tiles or cards; each child becomes a list item. */
export function CardGrid({ size = "card", columns, className, children, ...rest }: CardGridProps) {
	return (
		<ul {...rest} className={cx(classes.grid, classes[size], columns ? classes.even : undefined, className)}>
			{Children.toArray(children).map((child, index) => (
				<li key={isValidElement(child) ? child.key : index} className={classes.item}>
					{child}
				</li>
			))}
		</ul>
	);
}
