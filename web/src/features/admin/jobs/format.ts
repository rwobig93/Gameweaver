import type { RunView } from "./api";

/** Run time as text such as `12 s`, or `-` while the run has no end. */
export function durationOf(run: Pick<RunView, "started_at" | "finished_at">): string {
	if (!run.finished_at) {
		return "-";
	}
	const ms = Date.parse(run.finished_at) - Date.parse(run.started_at);
	if (Number.isNaN(ms) || ms < 0) {
		return "-";
	}
	if (ms < 1000) {
		return `${ms} ms`;
	}
	const seconds = Math.round(ms / 1000);
	if (seconds < 120) {
		return `${seconds} s`;
	}
	return `${Math.round(seconds / 60)} min`;
}

export function outcomeTone(outcome: string): "success" | "warning" | "error" | "info" {
	if (outcome === "success") {
		return "success";
	}
	if (outcome === "running") {
		return "info";
	}
	return outcome === "failed" || outcome === "timeout" ? "error" : "warning";
}

/** Who or what started the run. */
export function startedBy(run: Pick<RunView, "trigger" | "started_by">): string {
	if (run.trigger !== "manual") {
		return "Schedule";
	}
	if (!run.started_by) {
		return "The server";
	}
	return run.started_by.name ?? "A deleted account";
}

/** `12 of 120` for a stage with a known size, the count alone otherwise, nothing before the first item. */
export function progressText(run: Pick<RunView, "done" | "total">): string {
	if (run.total) {
		return `${run.done} of ${run.total}`;
	}
	return run.done > 0 ? `${run.done} done` : "";
}

/** What a screen reader hears of a run: its stage, progress in quarters and the end, so it is not told every item. */
export function announcement(run: Pick<RunView, "outcome" | "stage" | "done" | "total">): string {
	if (run.outcome !== "running") {
		return `Run ended: ${run.outcome}`;
	}
	const quarter = run.total ? `, ${Math.floor(Math.min(1, run.done / run.total) * 4) * 25} percent` : "";
	return `${run.stage || "Running"}${quarter}`;
}
