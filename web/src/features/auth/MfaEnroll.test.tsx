import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError } from "@/lib/api/errors";
import { axeViolations } from "@/test/axe";
import { authApi, type Enrollment, type LinkedIdentity, type MfaStatus } from "./api";
import { MfaEnroll, qrImageSource } from "./MfaEnroll";

const replace = vi.fn();
const push = vi.fn();
vi.mock("@tanstack/react-router", () => ({ useRouter: () => ({ history: { push, replace } }) }));

const OFF: MfaStatus = { enabled: false, enabled_at: null, pending: false, recovery_codes_left: 0 };
const SVG = '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>';
const ENROLLMENT: Enrollment = { otpauth_uri: "otpauth://totp/x", qr_svg: SVG, secret: "ABCDEFGHIJKLMNOP" };
const CODES = ["aaaaaaaaaa", "bbbbbbbbbb"];

function renderEnroll() {
	const client = new QueryClient({ defaultOptions: { mutations: { retry: false }, queries: { retry: false } } });
	return render(
		<QueryClientProvider client={client}>
			<MfaEnroll returnTo="/servers" />
		</QueryClientProvider>,
	);
}

describe("MfaEnroll", () => {
	beforeEach(() => vi.spyOn(authApi, "mfaStatus").mockResolvedValue(OFF));
	afterEach(() => {
		vi.restoreAllMocks();
		push.mockReset();
		replace.mockReset();
	});

	it("needs the current password, shows the QR and the key, then the recovery codes once", async () => {
		const password = crypto.randomUUID();
		const begin = vi.spyOn(authApi, "beginEnrollment").mockResolvedValue(ENROLLMENT);
		const confirm = vi.spyOn(authApi, "confirmEnrollment").mockResolvedValue(CODES);
		const { container } = renderEnroll();

		await userEvent.type(await screen.findByLabelText("Current password"), password);
		await userEvent.click(screen.getByRole("button", { name: "Continue" }));
		expect(begin).toHaveBeenCalledWith(password);

		const image = await screen.findByRole("img", { name: "QR code for your authenticator app" });
		expect(image.getAttribute("src")).toBe(qrImageSource(SVG));
		expect(container.querySelector("[style]")).toBeNull();
		expect(screen.getByText("ABCD EFGH IJKL MNOP")).toBeInTheDocument();
		expect(await axeViolations(container)).toEqual([]);

		await userEvent.type(screen.getByLabelText("Code from the app"), "123456");
		await userEvent.click(screen.getByRole("button", { name: "Turn on two-factor authentication" }));
		expect(confirm).toHaveBeenCalledWith("123456");

		expect(await screen.findByRole("list", { name: "Recovery codes" })).toHaveTextContent("aaaaaaaaaabbbbbbbbbb");
		expect(screen.getByRole("link", { name: "Download recovery codes" })).toHaveAttribute("download", "gameweaver-recovery-codes.txt");
		expect(screen.queryByText("ABCD EFGH IJKL MNOP")).toBeNull();
		const next = screen.getByRole("button", { name: "Continue" });
		expect(next).toBeDisabled();
		await userEvent.click(screen.getByRole("switch", { name: "I have saved these codes" }));
		await userEvent.click(next);
		expect(replace).toHaveBeenCalledWith("/servers");
		expect(screen.queryByRole("list", { name: "Recovery codes" })).toBeNull();
	});

	it("shows the server text for a wrong password and clears the field", async () => {
		vi.spyOn(authApi, "beginEnrollment").mockRejectedValue(new ApiError(400, "validation", "the current password is incorrect", "r1"));
		renderEnroll();
		await userEvent.type(await screen.findByLabelText("Current password"), "wrong");
		await userEvent.click(screen.getByRole("button", { name: "Continue" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("the current password is incorrect");
		expect(screen.getByLabelText("Current password")).toHaveValue("");
	});

	it("offers provider re-authentication when the account has no password", async () => {
		const begin = vi.spyOn(authApi, "beginEnrollment").mockRejectedValue(new ApiError(403, "reauth_required", "sign in again", "r1"));
		const identities: LinkedIdentity[] = [
			{
				id: "i1",
				provider: "corp",
				provider_name: "Corp SSO",
				kind: "oidc",
				reauth_supported: true,
				created_at: "",
				email_at_link: null,
				last_used_at: null,
			},
			{
				id: "i2",
				provider: "discord",
				provider_name: "Discord",
				kind: "discord",
				reauth_supported: false,
				created_at: "",
				email_at_link: null,
				last_used_at: null,
			},
		];
		vi.spyOn(authApi, "identities").mockResolvedValue(identities);
		renderEnroll();
		await userEvent.click(await screen.findByRole("button", { name: "My account has no password" }));
		expect(begin).toHaveBeenCalledWith(null);
		expect(await screen.findByRole("button", { name: "Confirm at Corp SSO" })).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Sign out and sign in again with Discord" })).toBeInTheDocument();
		expect(screen.getByText(/within 5 minutes/)).toBeInTheDocument();
	});

	it("says so when two-factor authentication is already on", async () => {
		vi.spyOn(authApi, "mfaStatus").mockResolvedValue({ ...OFF, enabled: true });
		renderEnroll();
		expect(await screen.findByText(/already on/)).toBeInTheDocument();
	});
});
