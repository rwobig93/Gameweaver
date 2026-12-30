import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { Button } from "./Button";
import { CopyButton } from "./CopyButton";
import { EmptyState } from "./EmptyState";
import { ErrorState } from "./ErrorState";
import { ProgressBar } from "./ProgressBar";
import { Skeleton } from "./Skeleton";
import { SUCCESS_TOAST_MS, Toaster } from "./Toaster";
import { useToast } from "./toastContext";

function ToastButtons() {
	const { toast } = useToast();
	return (
		<>
			<Button onClick={() => toast({ title: "Saved", tone: "success" })}>ok</Button>
			<Button onClick={() => toast({ title: "Save failed", description: "Disk full", tone: "error" })}>fail</Button>
		</>
	);
}

describe("Toaster", () => {
	beforeEach(() => vi.useFakeTimers({ shouldAdvanceTime: true }));
	afterEach(() => vi.useRealTimers());

	it("announces success in a notification region and dismisses it after 6 seconds", async () => {
		const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
		render(
			<Toaster>
				<ToastButtons />
			</Toaster>,
		);
		await user.click(screen.getByRole("button", { name: "ok" }));
		expect(await screen.findByRole("region", { name: /Notifications/ })).toBeInTheDocument();
		expect(await screen.findByText("Saved")).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
		await act(async () => {
			await vi.advanceTimersByTimeAsync(SUCCESS_TOAST_MS + 500);
		});
		expect(screen.queryByText("Saved")).toBeNull();
	});

	it("keeps an error until it is dismissed", async () => {
		const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
		render(
			<Toaster>
				<ToastButtons />
			</Toaster>,
		);
		await user.click(screen.getByRole("button", { name: "fail" }));
		expect(await screen.findByText("Disk full")).toBeInTheDocument();
		await act(async () => {
			await vi.advanceTimersByTimeAsync(60_000);
		});
		expect(screen.getByText("Save failed")).toBeInTheDocument();
		await user.click(screen.getByRole("button", { name: "Dismiss notification" }));
		expect(screen.queryByText("Save failed")).toBeNull();
	});

	it("pauses the timer while the toast has hover", async () => {
		const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
		render(
			<Toaster>
				<ToastButtons />
			</Toaster>,
		);
		await user.click(screen.getByRole("button", { name: "ok" }));
		const toast = await screen.findByText("Saved");
		await user.hover(toast);
		await act(async () => {
			await vi.advanceTimersByTimeAsync(SUCCESS_TOAST_MS * 3);
		});
		expect(screen.getByText("Saved")).toBeInTheDocument();
	});
});

describe("CopyButton", () => {
	it("copies the text and announces it", async () => {
		const user = userEvent.setup();
		render(<CopyButton text="abc-123" label="Copy id" />);
		await user.click(screen.getByRole("button", { name: "Copy id" }));
		expect(await screen.findByText("Copied to clipboard")).toBeInTheDocument();
		expect(await navigator.clipboard.readText()).toBe("abc-123");
	});
});

describe("EmptyState", () => {
	it("shows the explanation, action and documentation link", async () => {
		render(
			<EmptyState title="No servers yet" description="Install a game to get started." action={<Button>Add server</Button>} docsHref="/docs/servers" />,
		);
		expect(screen.getByRole("region", { name: "No servers yet" })).toBeInTheDocument();
		expect(screen.getByRole("heading", { name: "No servers yet" })).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Add server" })).toBeInTheDocument();
		expect(screen.getByRole("link", { name: "Read the documentation (opens in a new tab)" })).toHaveAttribute("href", "/docs/servers");
		expect(await axeViolations()).toEqual([]);
	});
});

describe("ErrorState", () => {
	it("is an alert with the request id, a retry action and copyable diagnostics", async () => {
		const user = userEvent.setup();
		const onRetry = vi.fn();
		render(<ErrorState message="Could not load hosts" requestId="req-42" onRetry={onRetry} />);
		expect(screen.getByRole("alert")).toHaveTextContent("Could not load hosts");
		expect(screen.getByText("Request id: req-42")).toBeInTheDocument();
		await user.click(screen.getByRole("button", { name: "Retry" }));
		expect(onRetry).toHaveBeenCalledOnce();
		await user.click(screen.getByRole("button", { name: "Copy diagnostics" }));
		expect(await navigator.clipboard.readText()).toContain("Request id: req-42");
		expect(await axeViolations()).toEqual([]);
	});
});

describe("ProgressBar and Skeleton", () => {
	it("exposes a named progressbar", () => {
		render(<ProgressBar label="Installing" value={40} />);
		expect(screen.getByRole("progressbar", { name: "Installing" })).toHaveAttribute("value", "40");
	});

	it("hides the skeleton from assistive technology", () => {
		const { container } = render(<Skeleton />);
		expect(container.firstElementChild).toHaveAttribute("aria-hidden", "true");
	});
});
