import { useState } from "react";
import { MdAutorenew, MdVisibility, MdVisibilityOff } from "react-icons/md";
import { generatePassword, IconButton, TextField, type TextFieldProps } from "@/components/ui";

/** A password the server accepts: it cannot start with `-` or `@`. */
export function generateSecret(): string {
	let value = generatePassword();
	while (/^[-@]/.test(value)) {
		value = generatePassword();
	}
	return value;
}

export interface SecretFieldProps extends Omit<TextFieldProps, "type" | "value" | "onChange" | "adornment"> {
	value: string;
	onValueChange: (value: string) => void;
}

/** Password input with a generate action and a visibility toggle; the value lives in memory only. */
export function SecretField({ value, onValueChange, ...rest }: SecretFieldProps) {
	const [visible, setVisible] = useState(false);
	return (
		<TextField
			{...rest}
			type={visible ? "text" : "password"}
			value={value}
			onChange={(event) => onValueChange(event.target.value)}
			autoComplete="new-password"
			spellCheck={false}
			autoCapitalize="off"
			adornment={
				<>
					<IconButton
						label={`Generate ${rest.label.toLowerCase()}`}
						intent="secondary"
						onClick={() => {
							onValueChange(generateSecret());
							setVisible(true);
						}}
					>
						<MdAutorenew />
					</IconButton>
					<IconButton
						label={`${visible ? "Hide" : "Show"} ${rest.label.toLowerCase()}`}
						intent="secondary"
						aria-pressed={visible}
						onClick={() => setVisible((current) => !current)}
					>
						{visible ? <MdVisibilityOff /> : <MdVisibility />}
					</IconButton>
				</>
			}
		/>
	);
}
