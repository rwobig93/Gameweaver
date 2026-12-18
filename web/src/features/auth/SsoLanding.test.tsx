import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { sessionClient } from "@/features/shell";
import { ApiError } from "@/lib/api/errors";
import { Route } from "@/routes/login_.sso";
import { fakeSession } from "@/test/session";
import { SsoLanding } from "./SsoLanding";

const replace = vi.fn();
const push = vi.fn();
vi.mock("@tanstack/react-router", async (original) => ({
	...(await original<typeof import("@tanstack/react-router")>()),
	useRouter: () => ({ history: { push, replace } }),
}));

describe("SsoLanding", () => {
	afterEach(() => {
		vi.restoreAllMocks();
		push.mockReset();
		replace.mockReset();
	});

	it("loads the session and goes to the return path after a provider sign-in", async () => {
		vi.spyOn(sessionClient, "load").mockResolvedValue(fakeSession());
		render(<SsoLanding result="ok" reason={undefined} flow="login" returnTo="/servers?tab=files" />);
		await waitFor(() => expect(replace).toHaveBeenCalledWith("/servers?tab=files"));
	});

	it("goes to enrollment when the account must enroll", async () => {
		const session = fakeSession();
		session.session.mfa_enrollment_required = true;
		vi.spyOn(sessionClient, "load").mockResolvedValue(session);
		render(<SsoLanding result="ok" reason={undefined} flow="login" returnTo="/servers" />);
		await waitFor(() => expect(replace).toHaveBeenCalledWith("/account/mfa?return_to=%2Fservers"));
	});

	it("goes to the second-factor page when a code is outstanding", async () => {
		vi.spyOn(sessionClient, "load").mockRejectedValue(new ApiError(403, "mfa_required", "Enter a code", "r1"));
		render(<SsoLanding result="ok" reason={undefined} flow="login" returnTo="/servers" />);
		await waitFor(() => expect(replace).toHaveBeenCalledWith("/mfa?return_to=%2Fservers"));
	});

	it("explains a failure in words, never with the raw reason, and retries at the sign-in page", async () => {
		render(<SsoLanding result="error" reason="not_linked" flow="login" returnTo="/servers" />);
		const alert = screen.getByRole("alert");
		expect(alert).toHaveTextContent("not linked to a Gameweaver user");
		expect(alert).not.toHaveTextContent("not_linked");
		await userEvent.click(screen.getByRole("button", { name: "Try again" }));
		expect(push).toHaveBeenCalledWith("/login?return_to=%2Fservers");
	});

	it("falls back to a generic message for an unknown reason", () => {
		render(<SsoLanding result="error" reason="surprise" flow="login" returnTo="/" />);
		expect(screen.getByRole("alert")).toHaveTextContent("did not work");
	});

	it("retries a link or re-confirmation at the page it started from", async () => {
		render(<SsoLanding result="error" reason="session_mismatch" flow="reauth" returnTo="/account/mfa" />);
		await userEvent.click(screen.getByRole("button", { name: "Try again" }));
		expect(push).toHaveBeenCalledWith("/account/mfa");
	});
});

describe("the /login/sso route search", () => {
	const validate = (search: Record<string, unknown>) =>
		(Route.options.validateSearch as (search: Record<string, unknown>) => Record<string, unknown>)(search);

	it("replaces every forged return path with the dashboard", () => {
		for (const forged of ["//evil.example", "/\\evil.example", "https://evil.example", "javascript:alert(1)", "/ //evil", "/api/v1/session", "evil"]) {
			expect(validate({ result: "ok", return_to: forged }).return_to, forged).toBe("/");
		}
	});

	it("keeps a same-origin relative path", () => {
		expect(validate({ result: "ok", return_to: "/servers/1?tab=files" }).return_to).toBe("/servers/1?tab=files");
	});

	it("drops values it does not know", () => {
		expect(validate({ result: "maybe", reason: 5 })).toEqual({});
	});
});
