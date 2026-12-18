import * as RadixSwitch from "@radix-ui/react-switch";
import { useId } from "react";
import classes from "./Switch.module.css";

export interface SwitchProps {
	label: string;
	checked?: boolean;
	defaultChecked?: boolean;
	onCheckedChange?: (checked: boolean) => void;
	disabled?: boolean;
}

export function Switch({ label, ...rest }: SwitchProps) {
	const id = useId();
	return (
		<span className={classes.row}>
			<RadixSwitch.Root {...rest} id={id} className={classes.root}>
				<RadixSwitch.Thumb className={classes.thumb} />
			</RadixSwitch.Root>
			<label htmlFor={id} className={classes.label}>
				{label}
			</label>
		</span>
	);
}
