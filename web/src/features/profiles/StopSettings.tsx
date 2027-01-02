import { Section, Stack } from "@/components/layout";
import { Badge, Button, FormRow, Select, Text, TextField } from "@/components/ui";
import type { Stop, StopMethod, StopSignal } from "./definition";

/** The time limit of a definition that names none. */
const DEFAULT_TIMEOUT_SECS = 60;

const METHODS: { value: StopMethod; label: string }[] = [
	{ value: "signal", label: "Signal" },
	{ value: "stdin", label: "Console command" },
	{ value: "rcon", label: "RCON command" },
];

const SIGNALS: { value: StopSignal; label: string }[] = [
	{ value: "sigterm", label: "SIGTERM" },
	{ value: "sigint", label: "SIGINT (Ctrl+C)" },
];

export interface StopSettingsProps {
	/** The stop in effect. */
	stop: Stop;
	/** Server messages by document location, such as `stop.command`. */
	errors: ReadonlyMap<string, string>;
	onMethodChange: (changes: Pick<Stop, "method" | "command" | "signal">) => void;
	onTimeoutChange: (seconds: number | undefined) => void;
	/** The time limit this profile sets itself; `stop` holds the one in effect. */
	timeout: number | undefined;
	/** Why the method, command and signal cannot be changed here. */
	methodLocked?: string | undefined;
	/** Shown on a profile that changes an inherited stop. */
	overridden?: boolean;
	/** Returns to the inherited method; offered while this profile has its own. */
	onReset?: (() => void) | undefined;
	readOnly?: boolean;
}

/** How a server is stopped: method, command, signal and the time limit before it is killed. */
export function StopSettings({
	stop,
	errors,
	onMethodChange,
	onTimeoutChange,
	timeout,
	methodLocked,
	overridden,
	onReset,
	readOnly = false,
}: StopSettingsProps) {
	const method = stop.method ?? "signal";
	const locked = readOnly || methodLocked !== undefined;
	return (
		<Section
			title="Stop"
			actions={
				onReset ? (
					<Button intent="neutral" disabled={locked} onClick={onReset}>
						Reset stop method
					</Button>
				) : undefined
			}
		>
			<Stack>
				{overridden === undefined ? null : <Badge tone={overridden ? "info" : "neutral"}>{overridden ? "Changed here" : "Inherited"}</Badge>}
				{methodLocked ? <Text tone="muted">{methodLocked}</Text> : null}
				<FormRow>
					<Select
						label="Stop method"
						showLabel
						disabled={locked}
						value={method}
						options={METHODS}
						error={errors.get("stop.method")}
						onValueChange={(value) => onMethodChange({ method: value as StopMethod })}
					/>
					{method === "signal" ? null : (
						<TextField
							label="Stop command"
							disabled={locked}
							spellCheck={false}
							value={stop.command ?? ""}
							error={errors.get("stop.command")}
							onChange={(event) => onMethodChange({ method, command: event.target.value })}
						/>
					)}
					{method === "stdin" ? null : (
						<Select
							label="Stop signal"
							showLabel
							disabled={locked}
							hint="Sent on Linux"
							value={stop.signal ?? "sigterm"}
							options={SIGNALS}
							error={errors.get("stop.signal")}
							onValueChange={(value) => onMethodChange({ method, signal: value as StopSignal })}
						/>
					)}
					<TextField
						label="Stop time limit (seconds)"
						type="number"
						min={1}
						max={3600}
						disabled={readOnly}
						hint="The server is killed after this long"
						placeholder={String(stop.graceful_timeout_secs ?? DEFAULT_TIMEOUT_SECS)}
						value={timeout ?? ""}
						error={errors.get("stop.graceful_timeout_secs")}
						onChange={(event) => onTimeoutChange(event.target.value === "" ? undefined : Number(event.target.value))}
					/>
				</FormRow>
			</Stack>
		</Section>
	);
}
