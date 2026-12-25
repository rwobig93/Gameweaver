import { Children, type ComponentPropsWithRef, isValidElement } from "react";
import { cx } from "@/components/ui/cx";
import classes from "./CardGrid.module.css";

export interface CardGridProps extends ComponentPropsWithRef<"ul"> {
	/** Column width: `tile` for figures, `card` for entities, `list` for one per row. */
	size?: "tile" | "card" | "list";
}

/** A list of tiles or cards; each child becomes a list item. */
export function CardGrid({ size = "card", className, children, ...rest }: CardGridProps) {
	return (
		<ul {...rest} className={cx(classes.grid, classes[size], className)}>
			{Children.toArray(children).map((child, index) => (
				<li key={isValidElement(child) ? child.key : index} className={classes.item}>
					{child}
				</li>
			))}
		</ul>
	);
}
