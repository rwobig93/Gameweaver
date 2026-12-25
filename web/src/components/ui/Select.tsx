import * as RadixSelect from "@radix-ui/react-select";
import { type ReactNode, useId } from "react";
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
	/** Shows the label above the control, as in forms. */
	showLabel?: boolean;
	hint?: ReactNode;
	error?: ReactNode;
	options: SelectOption[];
	value?: string;
	defaultValue?: string;
	onValueChange?: (value: string) => void;
	placeholder?: string;
	disabled?: boolean;
	className?: string;
}

export function Select({
	label,
	showLabel = false,
	hint,
	error,
	options,
	value,
	defaultValue,
	onValueChange,
	placeholder = "Select",
	disabled,
	className,
}: SelectProps) {
	const id = useId();
	const describedBy = [hint ? `${id}-hint` : null, error ? `${id}-error` : null].filter(Boolean).join(" ") || undefined;
	const control = (
		<RadixSelect.Root value={value} defaultValue={defaultValue} onValueChange={onValueChange} disabled={disabled}>
			<RadixSelect.Trigger
				id={id}
				className={cx(classes.trigger, className)}
				aria-label={label}
				aria-describedby={describedBy}
				aria-invalid={error ? true : undefined}
			>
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

	if (!showLabel && !hint && !error) {
		return control;
	}
	return (
		<div className={classes.field}>
			{showLabel ? (
				<label htmlFor={id} className={classes.label}>
					{label}
				</label>
			) : null}
			{control}
			{hint ? (
				<p id={`${id}-hint`} className={classes.hint}>
					{hint}
				</p>
			) : null}
			{error ? (
				<p id={`${id}-error`} className={classes.error}>
					{error}
				</p>
			) : null}
		</div>
	);
}
