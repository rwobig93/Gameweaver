import { useMemo, useState } from "react";
import { Alert, Select } from "@/components/ui";
import { LogList } from "@/features/console";
import type { JobLogLevel } from "@/lib/protocol/gen/browser/JobLogLevel";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { JobLog, type JobLogSnapshot } from "./jobLog";

const LEVELS: Record<string, readonly JobLogLevel[]> = {
	all: ["info", "warning", "error"],
	warning: ["warning", "error"],
	error: ["error"],
};
const LEVEL_OPTIONS = [
	{ value: "all", label: "All levels" },
	{ value: "warning", label: "Warnings and errors" },
	{ value: "error", label: "Errors only" },
];

export interface RunLogViewProps {
	job: string;
	log: JobLogSnapshot;
	/** Lines the server left out of the middle of the log. */
	dropped: number;
	running: boolean;
}

/** The log of a run as plain text, filtered by level; it follows new lines until the reader scrolls up. */
export function RunLogView({ job, log, dropped, running }: RunLogViewProps) {
	const [level, setLevel] = useState("all");
	const items = useMemo(() => JobLog.items(log, LEVELS[level] ?? []), [log, level]);
	const empty = log.lines.length > 0 ? "No lines of this level" : running ? "Nothing logged yet" : "This run has no log";
	return (
		<div className={classes.form}>
			{dropped > 0 ? <Alert tone="info">This log was shortened: {dropped} lines were left out of its middle</Alert> : null}
			<ActionError error={log.error} />
			<LogList
				items={items}
				label="Job log"
				fileName={`job-${job}`}
				emptyText={empty}
				actions={<Select label="Level" options={LEVEL_OPTIONS} value={level} onValueChange={setLevel} />}
			/>
		</div>
	);
}
