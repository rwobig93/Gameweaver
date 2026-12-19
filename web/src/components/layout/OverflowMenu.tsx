import * as Menu from "@radix-ui/react-dropdown-menu";
import type { ReactNode } from "react";
import { MdMoreVert } from "react-icons/md";
import { IconButton } from "@/components/ui";
import { cx } from "@/components/ui/cx";
import classes from "./FloatingToolbar.module.css";

export interface OverflowItem {
	id: string;
	label: string;
	icon?: ReactNode;
	/** Why the item is off; shown under the label. */
	disabledReason?: string | undefined;
	danger?: boolean;
	onSelect: () => void;
}

export interface OverflowMenuProps {
	/** Accessible name of the trigger. */
	label: string;
	items: readonly OverflowItem[];
}

/** A button that opens a menu of less common actions; disabled items say why. */
export function OverflowMenu({ label, items }: OverflowMenuProps) {
	if (items.length === 0) {
		return null;
	}
	return (
		<Menu.Root>
			<Menu.Trigger asChild>
				<IconButton label={label} intent="secondary">
					<MdMoreVert />
				</IconButton>
			</Menu.Trigger>
			<Menu.Portal>
				<Menu.Content className={classes.menu} align="end" sideOffset={4}>
					{items.map((item) => (
						<Menu.Item
							key={item.id}
							className={cx(classes.item, item.danger ? classes.danger : undefined)}
							disabled={Boolean(item.disabledReason)}
							onSelect={item.onSelect}
						>
							{item.icon ? <span aria-hidden="true">{item.icon}</span> : null}
							<span>
								{item.label}
								{item.disabledReason ? <span className={classes.hint}>{item.disabledReason}</span> : null}
							</span>
						</Menu.Item>
					))}
				</Menu.Content>
			</Menu.Portal>
		</Menu.Root>
	);
}
