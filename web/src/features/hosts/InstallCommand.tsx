import { Stack } from "@/components/layout";
import { CodeBlock, Text } from "@/components/ui";

export interface InstallCommandProps {
	/** Names the command for readers and for the copy button. */
	label: string;
	command: string;
}

/** A command to run on the host with a button that copies it. */
export function InstallCommand({ label, command }: InstallCommandProps) {
	return (
		<Stack gap="sm">
			<Text tone="muted" size="sm">
				{label}
			</Text>
			<CodeBlock code={command} label={label.toLowerCase()} />
		</Stack>
	);
}
