import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { type ConnectionState, wsManager } from "@/lib/ws/manager";
import { ConnectionBanner } from "./ConnectionBanner";

const navigate = vi.fn();
vi.mock("@tanstack/react-router", () => ({
	useRouter: () => ({ navigate, history: { push: vi.fn() }, state: { location: { href: "/servers" } } }),
}));

function show(state: ConnectionState): ReactNode {
	act(() => wsManager.state.set(state));
	return null;
}

describe("ConnectionBanner", () => {
	afterEach(() => act(() => wsManager.state.set({ kind: "connecting", lastSeenAt: null })));

	it("is hidden while live and while connecting", () => {
		render(<ConnectionBanner />);
		show({ kind: "live", lastSeenAt: 1 });
		expect(screen.queryByRole("status")).toBeNull();
		show({ kind: "connecting", lastSeenAt: null });
		expect(screen.queryByRole("status")).toBeNull();
	});

	it("shows the reconnecting state with a retry button", async () => {
		const retry = vi.spyOn(wsManager, "retryNow").mockImplementation(() => undefined);
		render(<ConnectionBanner />);
		show({ kind: "reconnecting", attempt: 1, nextAt: Date.now() + 5000, lastSeenAt: null });
		expect(screen.getByRole("status")).toHaveTextContent("Connection lost. Reconnecting");
		await userEvent.click(screen.getByRole("button", { name: "Retry now" }));
		expect(retry).toHaveBeenCalledTimes(1);
		retry.mockRestore();
	});

	it("says the server is unreachable and shows the last seen time after repeated failures", () => {
		render(<ConnectionBanner />);
		show({ kind: "reconnecting", attempt: 4, nextAt: Date.now() + 5000, lastSeenAt: new Date(2030, 0, 1, 12, 30).getTime() });
		expect(screen.getByRole("status")).toHaveTextContent(/Server unreachable\. Last update at/);
	});

	it("offers to sign in again when the session ended", async () => {
		render(<ConnectionBanner />);
		show({ kind: "refused", reason: "session_ended", lastSeenAt: null });
		expect(screen.getByRole("status")).toHaveTextContent("Your session ended");
		await userEvent.click(screen.getByRole("button", { name: "Sign in again" }));
		expect(navigate).toHaveBeenCalledWith({ to: "/login", search: { return_to: "/servers" } });
	});

	it("reports being offline", () => {
		render(<ConnectionBanner />);
		show({ kind: "offline", reason: "network", lastSeenAt: null });
		expect(screen.getByRole("status")).toHaveTextContent("You are offline.");
	});
});
