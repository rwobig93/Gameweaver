import { QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { reauthPrompt, sessionClient } from "@/features/shell";
import { queryKeys } from "@/lib/api/keys";
import { queryClient } from "@/lib/api/queryClient";
import { fakeSession } from "@/test/session";
import { authApi, type SignedIn } from "./api";
import { ReauthModal } from "./ReauthModal";

const PASSWORD = crypto.randomUUID();

function renderModal() {
	return render(
		<QueryClientProvider client={queryClient}>
			<input aria-label="Draft" defaultValue="" />
			<ReauthModal />
		</QueryClientProvider>,
	);
}

describe("ReauthModal", () => {
	beforeEach(() => queryClient.setQueryData(queryKeys.session.all(), fakeSession()));
	afterEach(() => {
		vi.restoreAllMocks();
		queryClient.clear();
	});

	it("stays closed until a request needs it", () => {
		renderModal();
		expect(screen.queryByRole("dialog")).toBeNull();
	});

	it("keeps the page underneath, signs in again and confirms the prompt", async () => {
		const login = vi
			.spyOn(authApi, "login")
			.mockResolvedValue({ mfa_required: false, mfa_enrollment_required: false, user: { id: "u1", username: "ada" } } as SignedIn);
		renderModal();
		await userEvent.type(screen.getByLabelText("Draft"), "unsaved text");
		let answer: Promise<boolean> | undefined;
		act(() => {
			answer = reauthPrompt.request();
		});
		expect(await screen.findByRole("dialog", { name: "Your session expired" })).toBeInTheDocument();
		expect(screen.getByLabelText("Username")).toHaveValue("ada");
		await userEvent.type(screen.getByLabelText("Password"), PASSWORD);
		await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
		expect(login).toHaveBeenCalledWith({ username: "ada", password: PASSWORD });
		await expect(answer).resolves.toBe(true);
		expect(screen.getByLabelText("Draft", { selector: "input" })).toHaveValue("unsaved text");
	});

	it("shows one generic message for a wrong password and keeps the prompt open", async () => {
		vi.spyOn(authApi, "login").mockRejectedValue(new Error("nope"));
		renderModal();
		act(() => void reauthPrompt.request());
		await userEvent.type(await screen.findByLabelText("Password"), "wrong");
		await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
		expect(await screen.findByRole("alert")).toBeInTheDocument();
		expect(screen.getByRole("dialog")).toBeInTheDocument();
		act(() => reauthPrompt.resolve(false));
	});

	it("does not accept a different account", async () => {
		vi.spyOn(authApi, "login").mockResolvedValue({
			mfa_required: false,
			mfa_enrollment_required: false,
			user: { id: "someone-else", username: "bob" },
		} as SignedIn);
		const logout = vi.spyOn(sessionClient, "logout").mockResolvedValue();
		renderModal();
		let settled = false;
		act(() => {
			void reauthPrompt.request().then(() => {
				settled = true;
			});
		});
		await userEvent.type(await screen.findByLabelText("Password"), PASSWORD);
		await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("different account");
		expect(logout).toHaveBeenCalled();
		expect(settled).toBe(false);
		act(() => reauthPrompt.resolve(false));
	});

	it("resolves false when the dialog is dismissed", async () => {
		renderModal();
		let answer: Promise<boolean> | undefined;
		act(() => {
			answer = reauthPrompt.request();
		});
		await userEvent.click(await screen.findByRole("button", { name: "Close" }));
		await expect(answer).resolves.toBe(false);
	});
});
