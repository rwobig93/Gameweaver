import { useState } from "react";
import { MdAutorenew, MdVisibility, MdVisibilityOff } from "react-icons/md";
import { generatePassword, IconButton, TextField, type TextFieldProps } from "@/components/ui";
import { type TextRule, textRuleIssue } from "@/features/servers/textRule";

/** A password the server and the game accept: it cannot start with `-` or `@`. */
export function generateSecret(rule?: TextRule | null): string {
	const length = Math.min(rule?.max_length ?? 24, 24);
	for (let attempt = 0; attempt < 20; attempt++) {
		const value = generatePassword(length);
		if (!/^[-@]/.test(value) && !textRuleIssue(rule, value)) {
			return value;
		}
	}
	// Letters and digits fit every rule
	return generatePassword(128)
		.replace(/[^A-Za-z0-9]/g, "")
		.slice(0, length);
}

export interface SecretFieldProps extends Omit<TextFieldProps, "type" | "value" | "onChange" | "adornment"> {
	value: string;
	onValueChange: (value: string) => void;
	/** The text the game takes. */
	rule?: TextRule | null | undefined;
}

/** Password input with a generate action and a visibility toggle; the value lives in memory only. */
export function SecretField({ value, onValueChange, rule, ...rest }: SecretFieldProps) {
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
						intent="neutral"
						onClick={() => {
							onValueChange(generateSecret(rule));
							setVisible(true);
						}}
					>
						<MdAutorenew />
					</IconButton>
					<IconButton
						label={`${visible ? "Hide" : "Show"} ${rest.label.toLowerCase()}`}
						intent="neutral"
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
