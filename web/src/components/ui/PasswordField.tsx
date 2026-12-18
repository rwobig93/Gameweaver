import { useState } from "react";
import { MdAutorenew, MdVisibility, MdVisibilityOff } from "react-icons/md";
import { IconButton } from "./Button";
import { generatePassword } from "./password";
import { TextField, type TextFieldProps } from "./TextField";

export interface PasswordFieldProps extends Omit<TextFieldProps, "type" | "value" | "onChange" | "adornment"> {
	value: string;
	onValueChange: (value: string) => void;
	/** Show the generate action; use with `autoComplete="new-password"`. */
	allowGenerate?: boolean;
}

export function PasswordField({ value, onValueChange, allowGenerate = false, autoComplete, ...rest }: PasswordFieldProps) {
	const [visible, setVisible] = useState(false);

	return (
		<TextField
			{...rest}
			type={visible ? "text" : "password"}
			value={value}
			onChange={(event) => onValueChange(event.target.value)}
			autoComplete={autoComplete ?? (allowGenerate ? "new-password" : "current-password")}
			spellCheck={false}
			autoCapitalize="off"
			adornment={
				<>
					{allowGenerate ? (
						<IconButton
							label="Generate password"
							intent="secondary"
							onClick={() => {
								onValueChange(generatePassword());
								setVisible(true);
							}}
						>
							<MdAutorenew />
						</IconButton>
					) : null}
					<IconButton
						label={visible ? "Hide password" : "Show password"}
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
