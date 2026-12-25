import { Alert } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";

/** A failed admin action: the server's reason, which names the rule that refused it, and the request id to quote. */
export function ActionError({ error }: { error: unknown }) {
	if (!error) {
		return null;
	}
	const { message, requestId } = describeError(error);
	return (
		<Alert tone="error">
			{message}
			{requestId ? ` (request id ${requestId})` : ""}
		</Alert>
	);
}
