import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { ApiError } from "@/lib/api/errors";
import { axeViolations } from "@/test/axe";
import { AcceptInvitationForm } from "./AcceptInvitationForm";
import { authApi } from "./api";
import { FORGOT_CONFIRMATION, ForgotPasswordForm } from "./ForgotPasswordForm";
import { RegisterForm } from "./RegisterForm";
import { ResetPasswordForm } from "./ResetPasswordForm";
import { tokenFromHash } from "./useFragmentToken";
import { VerifyEmail } from "./VerifyEmail";

vi.mock("@tanstack/react-router", () => ({
	Link: ({ to, children }: { to: string; children: ReactNode }) => <a href={to}>{children}</a>,
}));

function wrap(node: ReactNode) {
	const client = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
	return render(<QueryClientProvider client={client}>{node}</QueryClientProvider>);
}

const PASSWORD = `${crypto.randomUUID()}-pw`;

function setHash(hash: string): void {
	window.history.replaceState(null, "", `/page${hash}`);
}

describe("tokenFromHash", () => {
	it("reads the token from the fragment only", () => {
		expect(tokenFromHash("#token=abc123")).toBe("abc123");
		expect(tokenFromHash("")).toBeNull();
		expect(tokenFromHash("#other=1")).toBeNull();
		expect(tokenFromHash(`#token=${"a".repeat(300)}`)).toBeNull();
	});
});

describe("ForgotPasswordForm", () => {
	afterEach(() => vi.restoreAllMocks());

	it("shows the same confirmation whatever the server did with the address", async () => {
		vi.spyOn(authApi, "forgotPassword").mockResolvedValue();
		const first = wrap(<ForgotPasswordForm />);
		expect(await axeViolations(first.container)).toEqual([]);
		await userEvent.type(screen.getByLabelText("Email"), "known@example.test");
		await userEvent.click(screen.getByRole("button", { name: "Send reset link" }));
		expect(await screen.findByRole("status")).toHaveTextContent(FORGOT_CONFIRMATION);
		first.unmount();

		const second = wrap(<ForgotPasswordForm />);
		await userEvent.type(screen.getByLabelText("Email"), "unknown@example.test");
		await userEvent.click(screen.getByRole("button", { name: "Send reset link" }));
		expect(await screen.findByRole("status")).toHaveTextContent(FORGOT_CONFIRMATION);
		second.unmount();
	});

	it("tells the person when they are rate limited", async () => {
		vi.spyOn(authApi, "forgotPassword").mockRejectedValue(new ApiError(429, "rate_limited", "slow down", "r1"));
		wrap(<ForgotPasswordForm />);
		await userEvent.type(screen.getByLabelText("Email"), "a@example.test");
		await userEvent.click(screen.getByRole("button", { name: "Send reset link" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("Too many attempts");
	});
});

describe("ResetPasswordForm", () => {
	afterEach(() => {
		vi.restoreAllMocks();
		setHash("");
	});

	it("posts the fragment token with the new password and removes the fragment from the address", async () => {
		setHash("#token=tok-123");
		const reset = vi.spyOn(authApi, "resetPassword").mockResolvedValue();
		wrap(<ResetPasswordForm />);
		await waitFor(() => expect(window.location.hash).toBe(""));
		await userEvent.type(screen.getByLabelText("New password"), PASSWORD);
		await userEvent.click(screen.getByRole("button", { name: "Set new password" }));
		expect(reset).toHaveBeenCalledWith("tok-123", PASSWORD);
		expect(await screen.findByRole("status")).toHaveTextContent("Your password was changed");
	});

	it("explains a missing token and offers a new link", () => {
		setHash("");
		wrap(<ResetPasswordForm />);
		expect(screen.getByRole("alert")).toHaveTextContent("incomplete");
		expect(screen.getByRole("link", { name: "Request a new link" })).toHaveAttribute("href", "/forgot-password");
	});

	it("shows the server's expired-link message and offers a new link", async () => {
		setHash("#token=old");
		vi.spyOn(authApi, "resetPassword").mockRejectedValue(new ApiError(400, "validation", "the link is invalid or has expired", "r1"));
		wrap(<ResetPasswordForm />);
		await userEvent.type(screen.getByLabelText("New password"), PASSWORD);
		await userEvent.click(screen.getByRole("button", { name: "Set new password" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("the link is invalid or has expired");
		expect(screen.getByRole("link", { name: "Request a new link" })).toBeInTheDocument();
	});
});

describe("AcceptInvitationForm", () => {
	afterEach(() => {
		vi.restoreAllMocks();
		setHash("");
	});

	it("creates the account from the fragment token", async () => {
		setHash("#token=inv-9");
		const accept = vi.spyOn(authApi, "acceptInvitation").mockResolvedValue();
		wrap(<AcceptInvitationForm />);
		await userEvent.type(screen.getByLabelText("Username"), "grace");
		await userEvent.type(screen.getByLabelText("Password"), PASSWORD);
		await userEvent.click(screen.getByRole("button", { name: "Create account" }));
		expect(accept).toHaveBeenCalledWith({ token: "inv-9", username: "grace", password: PASSWORD });
		expect(await screen.findByRole("status")).toHaveTextContent("Your account is ready");
	});

	it("shows an invitation that is no longer valid", async () => {
		setHash("#token=inv-9");
		vi.spyOn(authApi, "acceptInvitation").mockRejectedValue(new ApiError(400, "validation", "the invitation is invalid or has expired", "r1"));
		wrap(<AcceptInvitationForm />);
		await userEvent.type(screen.getByLabelText("Username"), "grace");
		await userEvent.type(screen.getByLabelText("Password"), PASSWORD);
		await userEvent.click(screen.getByRole("button", { name: "Create account" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("the invitation is invalid or has expired");
	});
});

describe("VerifyEmail", () => {
	afterEach(() => {
		vi.restoreAllMocks();
		setHash("");
	});

	it("sends the token once and confirms", async () => {
		setHash("#token=ver-1");
		const verify = vi.spyOn(authApi, "verifyEmail").mockResolvedValue();
		wrap(<VerifyEmail />);
		expect(await screen.findByRole("status")).toHaveTextContent("confirmed");
		expect(verify).toHaveBeenCalledTimes(1);
		expect(verify).toHaveBeenCalledWith("ver-1");
	});

	it("shows an expired or used link", async () => {
		setHash("#token=ver-1");
		vi.spyOn(authApi, "verifyEmail").mockRejectedValue(new ApiError(400, "validation", "the link is invalid or has expired", "r1"));
		wrap(<VerifyEmail />);
		expect(await screen.findByRole("alert")).toHaveTextContent("the link is invalid or has expired");
	});
});

describe("RegisterForm", () => {
	afterEach(() => vi.restoreAllMocks());

	it("gives one confirmation whether or not the details were usable", async () => {
		vi.spyOn(authApi, "register").mockResolvedValue();
		wrap(<RegisterForm />);
		await userEvent.type(screen.getByLabelText("Username"), "grace");
		await userEvent.type(screen.getByLabelText("Email"), "grace@example.test");
		await userEvent.type(screen.getByLabelText("Password"), PASSWORD);
		await userEvent.click(screen.getByRole("button", { name: "Create account" }));
		expect(await screen.findByRole("status")).toHaveTextContent("If the details can be used");
	});

	it("says registration is closed on a 404", async () => {
		vi.spyOn(authApi, "register").mockRejectedValue(new ApiError(404, "not_found", "not found", "r1"));
		wrap(<RegisterForm />);
		await userEvent.type(screen.getByLabelText("Username"), "grace");
		await userEvent.type(screen.getByLabelText("Email"), "grace@example.test");
		await userEvent.type(screen.getByLabelText("Password"), PASSWORD);
		await userEvent.click(screen.getByRole("button", { name: "Create account" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("Registration is not open");
	});

	it("says registration is closed up front when the server reports it", () => {
		const register = vi.spyOn(authApi, "register");
		wrap(<RegisterForm closed />);
		expect(screen.getByRole("alert")).toHaveTextContent("Registration is not open");
		expect(screen.queryByLabelText("Username")).toBeNull();
		expect(register).not.toHaveBeenCalled();
	});
});
