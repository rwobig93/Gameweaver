import { useBlocker } from "@tanstack/react-router";
import { AlertDialog } from "@/components/ui";

/** Asks before leaving the page, or closing the tab, while `dirty`; moves inside the same page (tabs) are not blocked. */
export function EditGuard({ dirty }: { dirty: boolean }) {
	const blocker = useBlocker({
		shouldBlockFn: ({ current, next }) => dirty && current.pathname !== next.pathname,
		enableBeforeUnload: () => dirty,
		withResolver: true,
	});
	return (
		<AlertDialog
			open={blocker.status === "blocked"}
			onOpenChange={(open) => {
				if (!open) {
					blocker.reset?.();
				}
			}}
			title="Leave without saving?"
			description="This server has changes that were not saved. They are lost if you leave."
			cancelLabel="Stay"
			actionLabel="Leave"
			actionIntent="error"
			onAction={() => blocker.proceed?.()}
		/>
	);
}
