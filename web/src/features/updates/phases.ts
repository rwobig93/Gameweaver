/** One line of the progress checklist. */
export interface PhaseStep {
	key: string;
	label: string;
	state: "done" | "current" | "pending" | "failed";
}

const APPLY_STEPS: ReadonlyArray<readonly [string, string]> = [
	["precheck", "Pre-check"],
	["download", "Download and verify the release"],
	["maintenance", "Enter maintenance mode"],
	["snapshot", "Database snapshot"],
	["handover", "Hand over to the update helper"],
	["staged", "Helper verifies the release"],
	["applied", "Install and wait for the health check"],
	["restoring", "Restore the database snapshot"],
	["confirmed", "Confirmed"],
];

const ROLLBACK_STEPS: ReadonlyArray<readonly [string, string]> = [
	["precheck", "Pre-check"],
	["maintenance", "Enter maintenance mode"],
	["handover", "Hand over to the update helper"],
	["staged", "Put the previous version back"],
	["restoring", "Restore the database snapshot"],
	["applied", "Wait for the health check"],
	["confirmed", "Rolled back"],
];

/** Phases that end an attempt without reaching `confirmed`. */
const ENDINGS = new Set(["rolled_back", "failed", "interrupted"]);

/**
 * The checklist for an attempt in `phase`: steps before it are done, the phase itself is current (or failed when the
 * attempt ended there). The restore step shows only when the attempt restores the database.
 */
export function phaseSteps(action: string, phase: string, restoresDatabase: boolean): PhaseStep[] {
	const steps = (action === "rollback" ? ROLLBACK_STEPS : APPLY_STEPS).filter(([key]) => key !== "restoring" || restoresDatabase || phase === "restoring");
	if (ENDINGS.has(phase)) {
		const reached = steps.findIndex(([key]) => key === "applied");
		return steps.map(([key, label], index) => ({
			key,
			label,
			state: key === "confirmed" ? "failed" : index <= reached || key === "restoring" ? "done" : "pending",
		}));
	}
	const at = phase === "confirmed" ? steps.length : steps.findIndex(([key]) => key === phase);
	return steps.map(([key, label], index) => ({
		key,
		label,
		state: at < 0 ? "pending" : index < at ? "done" : index === at ? "current" : "pending",
	}));
}

/** A short sentence for the outcome of an ended attempt. */
export function outcomeText(outcome: string | null, to: string, from: string): string {
	switch (outcome) {
		case "succeeded":
			return `Gameweaver ${to} is running`;
		case "rolled_back":
			return `The update was rolled back; ${from} is running again`;
		case "interrupted":
			return "The update was interrupted; start the update helper to finish or undo it";
		case "failed":
			return "The update failed";
		default:
			return "";
	}
}
