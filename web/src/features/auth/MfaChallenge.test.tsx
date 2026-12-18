import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { MfaChallenge } from "./MfaChallenge";

const replace = vi.fn();
const push = vi.fn();
vi.mock("@tanstack/react-router", () => ({ useRouter: () => ({ history: { push, replace } }) }));

function json(status: number, body: unknown): Response {
	return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

const SIGNED_IN = { mfa_required: false, mfa_enrollment_required: false, user: {} };

describe("MfaChallenge", () => {
	afterEach(() => {
		vi.unstubAllGlobals();
		push.mockReset();
		replace.mockReset();
	});

	it("takes a one-time code, posts it and continues to the return path", async () => {
		const fetchMock = vi.fn(async () => json(200, SIGNED_IN));
		vi.stubGlobal("fetch", fetchMock);
		const { container } = render(<MfaChallenge returnTo="/servers" />);
		const input = screen.getByLabelText("Authenticator code");
		expect(input).toHaveAttribute("autocomplete", "one-time-code");
		expect(input).toHaveFocus();
		expect(await axeViolations(container)).toEqual([]);
		await userEvent.type(input, "123456");
		await userEvent.click(screen.getByRole("button", { name: "Verify" }));
		await waitFor(() => expect(replace).toHaveBeenCalledWith("/servers"));
		const request = (fetchMock.mock.calls[0] as unknown as [Request])[0];
		expect(await request.json()).toEqual({ code: "123456" });
	});

	it("sends a recovery code after the toggle", async () => {
		const fetchMock = vi.fn(async () => json(200, SIGNED_IN));
		vi.stubGlobal("fetch", fetchMock);
		render(<MfaChallenge returnTo="/" />);
		await userEvent.click(screen.getByRole("button", { name: "Use a recovery code" }));
		await userEvent.type(screen.getByLabelText("Recovery code"), "abcde12345");
		await userEvent.click(screen.getByRole("button", { name: "Verify" }));
		await waitFor(() => expect(replace).toHaveBeenCalled());
		const request = (fetchMock.mock.calls[0] as unknown as [Request])[0];
		expect(await request.json()).toEqual({ recovery_code: "abcde12345" });
	});

	it("goes on to enrollment when the account must still enroll", async () => {
		vi.stubGlobal(
			"fetch",
			vi.fn(async () => json(200, { ...SIGNED_IN, mfa_enrollment_required: true })),
		);
		render(<MfaChallenge returnTo="/servers" />);
		await userEvent.type(screen.getByLabelText("Authenticator code"), "123456");
		await userEvent.click(screen.getByRole("button", { name: "Verify" }));
		await waitFor(() => expect(replace).toHaveBeenCalledWith("/account/mfa?return_to=%2Fservers"));
	});

	it("shows the server message for a wrong code and stays on the page", async () => {
		vi.stubGlobal(
			"fetch",
			vi.fn(async () => json(400, { code: "mfa_invalid_code", message: "the code is wrong or was already used", request_id: "r1" })),
		);
		render(<MfaChallenge returnTo="/servers" />);
		await userEvent.type(screen.getByLabelText("Authenticator code"), "000000");
		await userEvent.click(screen.getByRole("button", { name: "Verify" }));
		expect(await screen.findByText("the code is wrong or was already used")).toBeInTheDocument();
		expect(replace).not.toHaveBeenCalled();
	});
});
