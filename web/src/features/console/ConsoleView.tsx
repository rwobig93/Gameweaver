import { useId, useState } from "react";
import { ErrorState, Select, Skeleton } from "@/components/ui";
import { cx } from "@/components/ui/cx";
import { ApiError } from "@/lib/api/errors";
import { CommandInput } from "./CommandInput";
import classes from "./Console.module.css";
import { LogList } from "./LogList";
import { useConsoleStream } from "./useConsoleStream";

export interface ConsoleStep {
	/** Step key as used in the topic `console:{id}:{key}`; ignored for the primary step. */
	key: string;
	label: string;
	/** The primary step uses the plain `console:{id}` topic. */
	primary?: boolean;
}

export interface ConsoleViewProps {
	serverId: string;
	serverName?: string;
	/** The server is running, so the input is enabled. */
	running: boolean;
	/** The user holds `server.console.write` on this server. */
	canWrite: boolean;
	rconAvailable?: boolean;
	/** Launch steps that have an output stream. The selector only shows when there is more than one. */
	steps?: readonly ConsoleStep[];
}

/** Live console of a server: output with scrollback, search and download, and the command input. */
export function ConsoleView({ serverId, serverName, running, canWrite, rconAvailable = false, steps = [] }: ConsoleViewProps) {
	const logId = useId();
	const [selected, setSelected] = useState<string | null>(null);
	const choice = steps.find((step) => step.key === selected) ?? steps.find((step) => step.primary) ?? steps[0];
	const step = choice && !choice.primary ? choice.key : null;
	const stream = useConsoleStream(serverId, step);
	const name = serverName ? `${serverName} console` : "Console";

	return (
		<section className={cx(classes.console, classes.surface)} aria-label={name}>
			{steps.length > 1 ? (
				<div className={classes.steps}>
					<Select
						label="Output of"
						showLabel
						options={steps.map((item) => ({ value: item.key, label: item.label }))}
						{...(choice ? { value: choice.key } : {})}
						onValueChange={setSelected}
					/>
				</div>
			) : null}
			{stream.error ? (
				<ErrorState
					message={stream.error.message}
					{...(stream.error instanceof ApiError ? { requestId: stream.error.requestId } : {})}
					onRetry={stream.reload}
				/>
			) : stream.loading && stream.items.length === 0 ? (
				<Skeleton shape="block" {...(classes.log ? { className: classes.log } : {})} />
			) : (
				<LogList id={logId} items={stream.items} total={stream.total} truncated={stream.truncated} label={name} fileName={`console-${serverId}`} />
			)}
			<CommandInput
				serverId={serverId}
				step={step}
				running={running}
				canWrite={canWrite}
				rconAvailable={rconAvailable}
				onReply={(output, truncated) => stream.addNote(truncated ? `${output}\n[reply truncated]` : output)}
				onLeave={() => document.getElementById(logId)?.focus()}
			/>
		</section>
	);
}
