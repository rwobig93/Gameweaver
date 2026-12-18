import { type KeyboardEvent, useId, useState } from "react";
import classes from "./Combobox.module.css";
import { Field } from "./Field";

export interface ComboboxOption {
	value: string;
	label: string;
}

export interface ComboboxProps {
	label: string;
	options: ComboboxOption[];
	/** Selected option value; the input shows its label until the user types. */
	value: string | null;
	onValueChange: (value: string | null) => void;
	placeholder?: string;
	hint?: string;
	error?: string;
	emptyText?: string;
}

/** Editable select following the ARIA 1.2 combobox pattern with a listbox popup. */
export function Combobox({ label, options, value, onValueChange, placeholder, hint, error, emptyText = "No matches" }: ComboboxProps) {
	const listId = useId();
	const [open, setOpen] = useState(false);
	const [query, setQuery] = useState<string | null>(null);
	const [active, setActive] = useState(0);

	const selected = options.find((option) => option.value === value) ?? null;
	const text = query ?? selected?.label ?? "";
	const needle = (query ?? "").trim().toLowerCase();
	const visible = needle ? options.filter((option) => option.label.toLowerCase().includes(needle)) : options;
	const activeIndex = Math.min(active, Math.max(visible.length - 1, 0));
	const optionId = (index: number) => `${listId}-option-${index}`;

	const close = () => {
		setOpen(false);
		setQuery(null);
	};

	const choose = (option: ComboboxOption) => {
		onValueChange(option.value);
		close();
	};

	const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
		switch (event.key) {
			case "ArrowDown":
				event.preventDefault();
				if (open) {
					setActive(Math.min(activeIndex + 1, visible.length - 1));
				}
				setOpen(true);
				break;
			case "ArrowUp":
				event.preventDefault();
				setOpen(true);
				setActive(Math.max(activeIndex - 1, 0));
				break;
			case "Enter":
				if (open && visible[activeIndex]) {
					event.preventDefault();
					choose(visible[activeIndex]);
				}
				break;
			case "Escape":
				if (open) {
					event.preventDefault();
					event.stopPropagation();
					close();
				}
				break;
			default:
		}
	};

	return (
		<Field label={label} hint={hint} error={error}>
			{(control) => (
				<div className={classes.root}>
					<input
						{...control}
						className={classes.input}
						role="combobox"
						aria-expanded={open}
						aria-controls={listId}
						aria-autocomplete="list"
						aria-activedescendant={open && visible[activeIndex] ? optionId(activeIndex) : undefined}
						autoComplete="off"
						placeholder={placeholder}
						value={text}
						onChange={(event) => {
							setQuery(event.target.value);
							setActive(0);
							setOpen(true);
							if (event.target.value === "") {
								onValueChange(null);
							}
						}}
						onKeyDown={onKeyDown}
						onBlur={close}
					/>
					<div id={listId} role="listbox" aria-label={label} className={classes.list} hidden={!open}>
						{visible.map((option, index) => (
							// Keyboard access is on the input via aria-activedescendant; options only need pointer selection
							<div
								key={option.value}
								id={optionId(index)}
								role="option"
								tabIndex={-1}
								aria-selected={option.value === value}
								data-active={index === activeIndex || undefined}
								className={classes.option}
								onMouseDown={(event) => event.preventDefault()}
								onClick={() => choose(option)}
								onKeyDown={() => undefined}
							>
								{option.label}
							</div>
						))}
						{visible.length === 0 ? <div className={classes.empty}>{emptyText}</div> : null}
					</div>
				</div>
			)}
		</Field>
	);
}
