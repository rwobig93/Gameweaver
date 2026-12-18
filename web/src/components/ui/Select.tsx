import * as RadixSelect from "@radix-ui/react-select";
import { MdCheck, MdExpandMore } from "react-icons/md";
import { cx } from "./cx";
import classes from "./Select.module.css";

export interface SelectOption {
	/** Must not be empty; Radix reserves the empty string for "no selection". */
	value: string;
	label: string;
	disabled?: boolean;
}

export interface SelectProps {
	/** Accessible name of the trigger. */
	label: string;
	options: SelectOption[];
	value?: string;
	defaultValue?: string;
	onValueChange?: (value: string) => void;
	placeholder?: string;
	disabled?: boolean;
	className?: string;
}

export function Select({ label, options, value, defaultValue, onValueChange, placeholder = "Select", disabled, className }: SelectProps) {
	return (
		<RadixSelect.Root value={value} defaultValue={defaultValue} onValueChange={onValueChange} disabled={disabled}>
			<RadixSelect.Trigger className={cx(classes.trigger, className)} aria-label={label}>
				<RadixSelect.Value placeholder={placeholder} />
				<RadixSelect.Icon aria-hidden="true">
					<MdExpandMore />
				</RadixSelect.Icon>
			</RadixSelect.Trigger>
			<RadixSelect.Portal>
				<RadixSelect.Content className={classes.content} position="popper" sideOffset={4}>
					<RadixSelect.Viewport className={classes.viewport}>
						{options.map((option) => (
							<RadixSelect.Item key={option.value} value={option.value} disabled={option.disabled} className={classes.item}>
								<RadixSelect.ItemText>{option.label}</RadixSelect.ItemText>
								<RadixSelect.ItemIndicator className={classes.indicator}>
									<MdCheck aria-hidden="true" />
								</RadixSelect.ItemIndicator>
							</RadixSelect.Item>
						))}
					</RadixSelect.Viewport>
				</RadixSelect.Content>
			</RadixSelect.Portal>
		</RadixSelect.Root>
	);
}
