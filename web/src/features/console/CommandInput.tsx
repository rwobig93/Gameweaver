import { useMutation } from "@tanstack/react-query";
import { type KeyboardEvent, useState } from "react";
import { MdSend } from "react-icons/md";
import { Button, Switch, TextField } from "@/components/ui";
import { stripUnsafe } from "./ansi";
import { consoleApi } from "./api";
import classes from "./Console.module.css";
import { CommandHistory } from "./history";

/** Longest command the server accepts, in bytes; characters are limited to the same number as a safe approximation. */
const MAX_COMMAND = 1024;

export interface CommandInputProps {
	serverId: string;
	/** Launch step the input targets; leave out for the primary stream. */
	step?: string | null;
	/** The server is running, so the console takes input. */
	running: boolean;
	/** The user holds `server.console.write` on this server. */
	canWrite: boolean;
	/** The game has RCON configured; the toggle only shows for the primary stream. */
	rconAvailable?: boolean;
	/** Called with the reply of an RCON command. */
	onReply?: (output: string, truncated: boolean) => void;
	/** Called on Escape; the input blurs when omitted. */
	onLeave?: () => void;
}

/** The reason the input is unavailable, or null when it works. */
export function inputBlockedReason(running: boolean, canWrite: boolean): string | null {
	if (!canWrite) {
		return "You need the console write permission to send commands";
	}
	if (!running) {
		return "Start the server to send commands";
	}
	return null;
}

/** Single-line console input with history on Up and Down and Escape to leave the field. */
export function CommandInput({ serverId, step, running, canWrite, rconAvailable = false, onReply, onLeave }: CommandInputProps) {
	const [value, setValue] = useState("");
	const [rcon, setRcon] = useState(false);
	const [history] = useState(() => new CommandHistory());
	const reason = inputBlockedReason(running, canWrite);
	const useRcon = rcon && rconAvailable && !step;

	const send = useMutation({
		mutationFn: async (command: string) => {
			if (useRcon) {
				const reply = await consoleApi.rcon(serverId, command);
				onReply?.(reply.output, reply.truncated);
			} else {
				await consoleApi.input(serverId, command, step ?? undefined);
			}
		},
		onSuccess: (_data, command) => {
			history.push(command);
			setValue("");
		},
	});

	const submit = (): void => {
		const command = stripUnsafe(value).trim();
		if (command !== "" && reason === null && !send.isPending) {
			send.mutate(command);
		}
	};

	const onKeyDown = (event: KeyboardEvent<HTMLInputElement>): void => {
		if (event.key === "ArrowUp") {
			const older = history.previous(value);
			if (older !== null) {
				event.preventDefault();
				setValue(older);
			}
		} else if (event.key === "ArrowDown") {
			const newer = history.next();
			if (newer !== null) {
				event.preventDefault();
				setValue(newer);
			}
		} else if (event.key === "Escape") {
			event.preventDefault();
			if (onLeave) {
				onLeave();
			} else {
				event.currentTarget.blur();
			}
		}
	};

	return (
		<form
			className={classes.inputRow}
			onSubmit={(event) => {
				event.preventDefault();
				submit();
			}}
		>
			<div className={classes.inputField}>
				<TextField
					label={useRcon ? "RCON command" : "Console command"}
					value={value}
					onChange={(event) => setValue(event.target.value)}
					onKeyDown={onKeyDown}
					disabled={reason !== null}
					maxLength={MAX_COMMAND}
					autoComplete="off"
					autoCapitalize="off"
					spellCheck={false}
					hint={reason ?? "Enter sends, Up and Down browse history, Escape leaves the field"}
				/>
			</div>
			{rconAvailable && !step ? <Switch label="RCON" checked={rcon} onCheckedChange={setRcon} disabled={reason !== null} /> : null}
			<Button
				type="submit"
				intent="primary"
				variant="filled"
				startIcon={<MdSend aria-hidden="true" />}
				pending={send.isPending}
				disabled={reason !== null || value.trim() === ""}
			>
				Send
			</Button>
		</form>
	);
}
