import markUrl from "@/assets/brand/gameweaver-small.svg";
import classes from "./BrandMark.module.css";

export interface BrandMarkProps {
	/** Rendered width and height in px; the artwork is the variant redrawn for sizes up to 32 px. */
	size?: number;
	/** Set when a visible "Gameweaver" label sits next to the mark, so assistive technology reads the name once. */
	decorative?: boolean;
}

/** The Gameweaver icon (transparent variant, readable on every theme). */
export function BrandMark({ size = 32, decorative = false }: BrandMarkProps) {
	return <img className={classes.mark} src={markUrl} alt={decorative ? "" : "Gameweaver"} width={size} height={size} />;
}
