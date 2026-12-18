import * as RadixTooltip from "@radix-ui/react-tooltip";
import type { ReactNode } from "react";
import classes from "./Tooltip.module.css";

export interface TooltipProps {
	content: ReactNode;
	/** The element the tooltip describes; it must accept a ref and focus. */
	children: ReactNode;
	side?: "top" | "right" | "bottom" | "left";
	delayDuration?: number;
}

export function Tooltip({ content, children, side = "top", delayDuration = 400 }: TooltipProps) {
	return (
		<RadixTooltip.Provider delayDuration={delayDuration}>
			<RadixTooltip.Root>
				<RadixTooltip.Trigger asChild>{children}</RadixTooltip.Trigger>
				<RadixTooltip.Portal>
					<RadixTooltip.Content className={classes.content} side={side} sideOffset={6}>
						{content}
					</RadixTooltip.Content>
				</RadixTooltip.Portal>
			</RadixTooltip.Root>
		</RadixTooltip.Provider>
	);
}
