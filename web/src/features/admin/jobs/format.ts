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
