import type { JobRunEvent } from "@/lib/protocol/gen/browser/JobRunEvent";
import type { RunView } from "./api";

/**
 * The run to show when `next` was read after `current` was shown. A read can answer after a newer live event arrived, so
 * an end is never taken back and progress never goes backward.
 */
export function newestRun(current: RunView | undefined, next: RunView): RunView {
	if (!current || current.id !== next.id || next.outcome !== "running") {
		return next;
	}
	return current.outcome !== "running" || (current.progress_at ?? "") > (next.progress_at ?? "") ? current : next;
}

/** `run` as a `job_run` event reports it; the event leaves out who started it and when it ended. */
export function applyRunEvent(run: RunView, event: JobRunEvent): RunView {
	return newestRun(run, {
		...run,
		outcome: event.outcome,
		stage: event.stage,
		done: event.done,
		total: event.total ?? null,
		message: event.message,
		counters: event.counters,
		log_lines: event.log_lines,
		log_dropped: event.log_dropped,
		progress_at: event.at,
	});
}
