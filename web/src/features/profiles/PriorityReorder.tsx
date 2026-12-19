import { type DragEvent, type KeyboardEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { MdArrowDownward, MdArrowUpward, MdDragIndicator } from "react-icons/md";
import { IconButton } from "@/components/ui";
import { cx } from "@/components/ui/cx";
import classes from "./PriorityReorder.module.css";

export interface ReorderEntry {
	id: string;
	label: string;
	/** Secondary text under the label. */
	detail?: ReactNode;
	/** Extra controls shown after the move buttons. */
	actions?: ReactNode;
}

export interface PriorityReorderProps {
	/** Accessible name of the list. */
	label: string;
	entries: ReorderEntry[];
	/** Receives the ids in their new order. */
	onReorder: (ids: string[]) => void;
	disabled?: boolean;
}

/**
 * An ordered list that can be reordered by dragging the handle, by Arrow Up and Arrow Down on the focused handle,
 * or with the Move up and Move down buttons, so no step needs a pointer drag.
 */
export function PriorityReorder({ label, entries, onReorder, disabled = false }: PriorityReorderProps) {
	const [dragged, setDragged] = useState<string | null>(null);
	const [over, setOver] = useState<string | null>(null);
	const [announcement, setAnnouncement] = useState("");
	const pendingFocus = useRef<{ id: string; control: "handle" | "up" | "down" } | null>(null);
	const handles = useRef(new Map<string, HTMLElement>());
	const ids = entries.map((entry) => entry.id);

	// Runs after every render so focus follows the moved entry once the parent has applied the new order
	useEffect(() => {
		const wanted = pendingFocus.current;
		if (wanted) {
			pendingFocus.current = null;
			const node = handles.current.get(`${wanted.id}:${wanted.control}`);
			const button = node?.querySelector("button");
			(button && !button.disabled ? button : handles.current.get(`${wanted.id}:handle`))?.focus();
		}
	});

	const moveTo = (from: number, target: number, control: "handle" | "up" | "down") => {
		const entry = entries[from];
		if (!entry || target < 0 || target >= ids.length || target === from) {
			return;
		}
		const next = [...ids];
		next.splice(from, 1);
		next.splice(target, 0, entry.id);
		onReorder(next);
		setAnnouncement(`${entry.label} moved to position ${target + 1} of ${ids.length}`);
		pendingFocus.current = { id: entry.id, control };
	};

	const onHandleKey = (event: KeyboardEvent, index: number) => {
		if (event.key === "ArrowUp" || event.key === "ArrowDown") {
			event.preventDefault();
			moveTo(index, index + (event.key === "ArrowUp" ? -1 : 1), "handle");
		}
	};

	const onDrop = (event: DragEvent, target: number) => {
		event.preventDefault();
		const from = dragged ? ids.indexOf(dragged) : -1;
		setDragged(null);
		setOver(null);
		moveTo(from, target, "handle");
	};

	const remember = (key: string) => (node: HTMLElement | null) => {
		if (node) {
			handles.current.set(key, node);
		} else {
			handles.current.delete(key);
		}
	};

	return (
		<>
			<ol className={classes.list} aria-label={label}>
				{entries.map((entry, index) => (
					<li
						key={entry.id}
						className={cx(
							classes.item,
							dragged === entry.id ? classes.dragging : undefined,
							over === entry.id && dragged !== entry.id ? classes.over : undefined,
						)}
						onDragOver={(event) => {
							if (dragged) {
								event.preventDefault();
								setOver(entry.id);
							}
						}}
						onDrop={(event) => onDrop(event, index)}
					>
						<button
							type="button"
							ref={remember(`${entry.id}:handle`)}
							className={classes.handle}
							disabled={disabled}
							aria-label={`Reorder ${entry.label}, position ${index + 1} of ${entries.length}. Use the arrow keys to move.`}
							draggable={!disabled}
							onDragStart={(event) => {
								setDragged(entry.id);
								event.dataTransfer.effectAllowed = "move";
								event.dataTransfer.setData("text/plain", entry.id);
							}}
							onDragEnd={() => {
								setDragged(null);
								setOver(null);
							}}
							onKeyDown={(event) => !disabled && onHandleKey(event, index)}
						>
							<MdDragIndicator aria-hidden="true" />
						</button>
						<span className={classes.position} aria-hidden="true">
							{index + 1}
						</span>
						<span className={classes.text}>
							{entry.label}
							{entry.detail ? <span className={classes.detail}>{entry.detail}</span> : null}
						</span>
						<span className={classes.buttons}>
							<span ref={remember(`${entry.id}:up`)}>
								<IconButton
									label={`Move ${entry.label} up`}
									intent="secondary"
									disabled={disabled || index === 0}
									onClick={() => moveTo(index, index - 1, "up")}
								>
									<MdArrowUpward />
								</IconButton>
							</span>
							<span ref={remember(`${entry.id}:down`)}>
								<IconButton
									label={`Move ${entry.label} down`}
									intent="secondary"
									disabled={disabled || index === entries.length - 1}
									onClick={() => moveTo(index, index + 1, "down")}
								>
									<MdArrowDownward />
								</IconButton>
							</span>
							{entry.actions}
						</span>
					</li>
				))}
			</ol>
			<p className={classes.status} role="status" aria-live="polite">
				{announcement}
			</p>
		</>
	);
}
