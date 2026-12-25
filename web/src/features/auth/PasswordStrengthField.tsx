import { PasswordField, ProgressBar, Text } from "@/components/ui";
import classes from "./AuthPage.module.css";
import { passwordStrength } from "./passwordStrength";

export interface PasswordStrengthFieldProps {
	value: string;
	onValueChange: (value: string) => void;
	label?: string;
	name?: string;
}

/** New-password input with the generator, the strength bar and its text; pasting is allowed so password managers work. */
export function PasswordStrengthField({ value, onValueChange, label = "Password", name = "password" }: PasswordStrengthFieldProps) {
	const strength = passwordStrength(value);
	return (
		<div className={classes.strength}>
			<PasswordField label={label} name={name} allowGenerate required value={value} onValueChange={onValueChange} />
			<ProgressBar label="Password strength" value={strength.percent} />
			<Text tone="muted" size="sm" aria-live="polite">
				{strength.label}
			</Text>
		</div>
	);
}
