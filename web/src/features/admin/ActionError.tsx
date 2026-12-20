import { describeError } from "@/lib/api/describeError";
import classes from "./Admin.module.css";

/** A failed admin action: the server's reason, which names the rule that refused it, and the request id to quote. */
export function ActionError({ error }: { error: unknown }) {
	if (!error) {
		return null;
	}
	const { message, requestId } = describeError(error);
	return (
		<p role="alert" className={classes.alert}>
			{message}
			{requestId ? ` (request id ${requestId})` : ""}
		</p>
	);
}
