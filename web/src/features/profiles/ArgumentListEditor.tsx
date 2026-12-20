import { MdAdd, MdDelete } from "react-icons/md";
import { Button, IconButton, TextField } from "@/components/ui";
import classes from "./DiscoveryReview.module.css";

export interface ArgumentListEditorProps {
	/** Accessible name of the group. */
	label: string;
	hint?: string;
	args: readonly string[];
	onChange: (args: string[]) => void;
}

/** Launch arguments as a list, one field each, so an argument can hold spaces. Blank entries are dropped by `cleanArguments`. */
export function ArgumentListEditor({ label, hint, args, onChange }: ArgumentListEditorProps) {
	const set = (index: number, value: string) => onChange(args.map((arg, position) => (position === index ? value : arg)));
	return (
		<fieldset className={classes.args}>
			<legend>{label}</legend>
			{hint ? <p>{hint}</p> : null}
			{args.map((arg, index) => (
				// Position is the identity of an argument: two arguments may be equal
				// biome-ignore lint/suspicious/noArrayIndexKey: entries have no other identity
				<div key={index} className={classes.arg}>
					<TextField label={`Argument ${index + 1}`} value={arg} spellCheck={false} onChange={(event) => set(index, event.target.value)} />
					<IconButton
						label={`Remove argument ${index + 1}`}
						intent="secondary"
						onClick={() => onChange(args.filter((_, position) => position !== index))}
					>
						<MdDelete />
					</IconButton>
				</div>
			))}
			<div>
				<Button intent="secondary" startIcon={<MdAdd aria-hidden="true" />} onClick={() => onChange([...args, ""])}>
					Add argument
				</Button>
			</div>
		</fieldset>
	);
}

/** The arguments to send: blank entries removed, the rest exactly as typed. */
export function cleanArguments(args: readonly string[]): string[] {
	return args.filter((arg) => arg.trim() !== "");
}
