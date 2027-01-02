import { ProgressBar, Text } from "@/components/ui";
import type { RunView } from "./api";
import { progressText } from "./format";

export interface RunProgressProps {
	run: Pick<RunView, "stage" | "done" | "total">;
	/** Names the bar. */
	label: string;
}

/** The stage of a running job and its bar, which is indeterminate while the job does not know how much there is. */
export function RunProgress({ run, label }: RunProgressProps) {
	const text = [run.stage, progressText(run)].filter(Boolean).join(": ");
	return (
		<div>
			{text ? (
				<Text as="div" size="sm">
					{text}
				</Text>
			) : null}
			<ProgressBar label={label} {...(run.total ? { value: Math.min(run.done, run.total), max: run.total } : {})} />
		</div>
	);
}
