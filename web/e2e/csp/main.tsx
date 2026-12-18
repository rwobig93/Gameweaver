import * as Popover from "@radix-ui/react-popover";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { StrictMode, useEffect, useRef } from "react";
import { createRoot } from "react-dom/client";
import { Button, Dialog, Select, Tooltip } from "@/components/ui";
import "@/styles/index.css";

function TerminalPanel() {
	const host = useRef<HTMLDivElement>(null);
	useEffect(() => {
		if (!host.current) {
			return;
		}
		const terminal = new Terminal({ rows: 8, cols: 60 });
		terminal.open(host.current);
		terminal.write("hello from xterm\r\n");
		return () => terminal.dispose();
	}, []);
	return <div ref={host} data-testid="terminal" />;
}

function Page() {
	return (
		<main>
			<Dialog trigger={<Button>Open dialog</Button>} title="Sample dialog" description="Dialog under CSP">
				<p>Body</p>
			</Dialog>
			<Popover.Root>
				<Popover.Trigger asChild>
					<Button>Open popover</Button>
				</Popover.Trigger>
				<Popover.Portal>
					<Popover.Content>Popover content</Popover.Content>
				</Popover.Portal>
			</Popover.Root>
			<Tooltip content="Tooltip text">
				<Button>Hover me</Button>
			</Tooltip>
			<Select
				label="Sample select"
				options={[
					{ value: "a", label: "Alpha" },
					{ value: "b", label: "Beta" },
				]}
			/>
			<TerminalPanel />
		</main>
	);
}

const root = document.getElementById("root");
if (root) {
	createRoot(root).render(
		<StrictMode>
			<Page />
		</StrictMode>,
	);
}
