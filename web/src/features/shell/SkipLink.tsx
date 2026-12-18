import classes from "./Shell.module.css";
import { MAIN_ID } from "./useRouteFocus";

/** First tab stop on every page; jumps over the app bar and navigation. */
export function SkipLink() {
	return (
		<a href={`#${MAIN_ID}`} className={classes.skip}>
			Skip to main content
		</a>
	);
}
