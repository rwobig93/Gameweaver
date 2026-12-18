import { useSyncExternalStore } from "react";
import { Dialog } from "@/components/ui";
import { MfaCodeForm } from "./MfaCodeForm";
import { stepUpPrompt } from "./stepUp";

/** Asks for a fresh authenticator or recovery code when the server demands a step-up, then confirms the session. */
export function MfaStepUpDialog() {
	const open = useSyncExternalStore(stepUpPrompt.open.subscribe, stepUpPrompt.open.getSnapshot);
	return (
		<Dialog
			open={open}
			onOpenChange={(next) => !next && stepUpPrompt.resolve(false)}
			title="Confirm it is you"
			description="This action needs a fresh second factor."
		>
			{open ? <MfaCodeForm onVerified={() => stepUpPrompt.resolve(true)} /> : null}
		</Dialog>
	);
}
