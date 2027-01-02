import * as RadixTooltip from "@radix-ui/react-tooltip";
import type { ReactNode } from "react";
import classes from "./Tooltip.module.css";

export interface TooltipProps {
	content: ReactNode;
	/** The element the tooltip describes; it must accept a ref and focus. */
	children: ReactNode;
	side?: "top" | "right" | "bottom" | "left";
	delayDuration?: number;
	/** Shows no tooltip and leaves the element as it is. */
	disabled?: boolean;
}

export function Tooltip({ content, children, side = "top", delayDuration = 400, disabled = false }: TooltipProps) {
	return (
		<RadixTooltip.Provider delayDuration={delayDuration}>
			<RadixTooltip.Root>
				<RadixTooltip.Trigger asChild>{children}</RadixTooltip.Trigger>
				{disabled ? null : (
					<RadixTooltip.Portal>
						<RadixTooltip.Content className={classes.content} side={side} sideOffset={6}>
							{content}
						</RadixTooltip.Content>
					</RadixTooltip.Portal>
				)}
			</RadixTooltip.Root>
		</RadixTooltip.Provider>
	);
}
