import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Button, Select, TextField } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import type { PersonMatch } from "./api";
import { grantsApi } from "./grantsApi";
import classes from "./People.module.css";
import { UserPicker } from "./UserPicker";

/** Share levels, weakest first; the server checks that the sharer may confer the one chosen. */
export const LEVELS = ["view", "start", "stop", "configure", "edit", "permission", "admin"] as const;
export type Level = (typeof LEVELS)[number];

export interface AddGrantFormProps {
	/** Accessible name of the form. */
	label: string;
	/** Adds the grant; resolves when it is stored. Errors are reported by the caller. */
	onAdd: (principalType: "user" | "role", principalId: string, permission: string) => Promise<void>;
}

/** Grants a level to a role or to a person found by name; shared by the server and host permission pages. */
export function AddGrantForm({ label, onAdd }: AddGrantFormProps) {
	const [type, setType] = useState<"user" | "role">("role");
	const [role, setRole] = useState("");
	const [person, setPerson] = useState<PersonMatch | null>(null);
	const [level, setLevel] = useState<Level>("view");
	const [pending, setPending] = useState(false);
	const roles = useQuery({ queryKey: queryKeys.servers.roles(), queryFn: () => grantsApi.roles(), retry: false });
	const principal = type === "user" ? (person?.id ?? "") : role.trim();

	return (
		<form
			className={classes.grant}
			aria-label={label}
			onSubmit={(event) => {
				event.preventDefault();
				setPending(true);
				onAdd(type, principal, `level:${level}`)
					.then(() => {
						setRole("");
						setPerson(null);
					})
					.catch(() => undefined)
					.finally(() => setPending(false));
			}}
		>
			<div className={classes.fields}>
				<Select
					label="Grant to"
					value={type}
					options={[
						{ value: "role", label: "A role" },
						{ value: "user", label: "A user" },
					]}
					onValueChange={(next) => setType(next === "user" ? "user" : "role")}
				/>
				{type === "user" ? (
					<UserPicker label="User" value={person} onChange={setPerson} />
				) : roles.data ? (
					<Select
						label="Role"
						{...(role ? { value: role } : {})}
						placeholder="Choose a role"
						options={roles.data.map((item) => ({ value: item.id, label: item.name }))}
						onValueChange={setRole}
					/>
				) : (
					<TextField label="Role id" value={role} onChange={(event) => setRole(event.target.value)} autoComplete="off" spellCheck={false} />
				)}
				<Select
					label="Level"
					value={level}
					options={LEVELS.map((item) => ({ value: item, label: item }))}
					onValueChange={(next) => setLevel(LEVELS.find((item) => item === next) ?? "view")}
				/>
			</div>
			<div>
				<Button type="submit" pending={pending} disabled={principal === ""}>
					Add grant
				</Button>
			</div>
		</form>
	);
}
