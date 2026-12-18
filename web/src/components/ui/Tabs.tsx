import * as RadixTabs from "@radix-ui/react-tabs";
import type { ReactNode } from "react";
import classes from "./Tabs.module.css";

export interface TabItem {
	value: string;
	label: string;
	content: ReactNode;
	disabled?: boolean;
}

export interface TabsProps {
	/** Accessible name of the tab list. */
	label: string;
	tabs: TabItem[];
	value?: string;
	defaultValue?: string;
	onValueChange?: (value: string) => void;
}

export function Tabs({ label, tabs, value, defaultValue, onValueChange }: TabsProps) {
	return (
		<RadixTabs.Root className={classes.root} value={value} defaultValue={defaultValue ?? tabs[0]?.value} onValueChange={onValueChange}>
			<RadixTabs.List className={classes.list} aria-label={label}>
				{tabs.map((tab) => (
					<RadixTabs.Trigger key={tab.value} value={tab.value} disabled={tab.disabled} className={classes.trigger}>
						{tab.label}
					</RadixTabs.Trigger>
				))}
			</RadixTabs.List>
			{tabs.map((tab) => (
				<RadixTabs.Content key={tab.value} value={tab.value} className={classes.panel}>
					{tab.content}
				</RadixTabs.Content>
			))}
		</RadixTabs.Root>
	);
}
