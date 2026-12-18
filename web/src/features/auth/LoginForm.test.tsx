import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError } from "@/lib/api/errors";
import { axeViolations } from "@/test/axe";
import { authApi, type SignedIn } from "./api";
import { LoginForm } from "./LoginForm";

const push = vi.fn();
vi.mock("@tanstack/react-router", () => ({ useRouter: () => ({ history: { push } }) }));

const SIGNED_IN = { mfa_required: false, mfa_enrollment_required: false } as SignedIn;
const PASSWORD = crypto.randomUUID();

function renderForm(local = false) {
	const client = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
	return render(
		<QueryClientProvider client={client}>
			<LoginForm returnTo="/servers?tab=files" local={local} />
		</QueryClientProvider>,
	);
}

async function fill(): Promise<void> {
	await userEvent.type(screen.getByLabelText("Username"), "ada");
	await userEvent.type(screen.getByLabelText("Password"), PASSWORD);
	await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
}

describe("LoginForm", () => {
	afterEach(() => {
		vi.restoreAllMocks();
		push.mockReset();
	});

	it("marks the fields for password managers and has no accessibility violations", async () => {
		const { container } = renderForm();
		expect(screen.getByLabelText("Username")).toHaveAttribute("autocomplete", "username");
		expect(screen.getByLabelText("Password")).toHaveAttribute("autocomplete", "current-password");
		expect(await axeViolations(container)).toEqual([]);
	});

	it("goes to the return path after signing in", async () => {
		const login = vi.spyOn(authApi, "login").mockResolvedValue(SIGNED_IN);
		renderForm();
		await fill();
		expect(login).toHaveBeenCalledWith({ username: "ada", password: PASSWORD });
		expect(push).toHaveBeenCalledWith("/servers?tab=files");
	});

	it("sends the local flag only when the page was opened for it", async () => {
		const login = vi.spyOn(authApi, "login").mockResolvedValue(SIGNED_IN);
		renderForm(true);
		await fill();
		expect(login).toHaveBeenCalledWith({ username: "ada", password: PASSWORD, local: true });
	});

	it("routes to the second factor page when one is outstanding", async () => {
		vi.spyOn(authApi, "login").mockResolvedValue({ ...SIGNED_IN, mfa_required: true });
		renderForm();
		await fill();
		expect(push).toHaveBeenCalledWith("/mfa?return_to=%2Fservers%3Ftab%3Dfiles");
	});

	it("shows one generic message for a rejected sign-in and clears the password", async () => {
		vi.spyOn(authApi, "login").mockRejectedValue(new ApiError(401, "unauthorized", "no such user", "r1"));
		renderForm();
		await fill();
		expect(await screen.findByRole("alert")).toHaveTextContent("Sign-in failed. Check your username and password.");
		expect(screen.getByLabelText("Password")).toHaveValue("");
		expect(push).not.toHaveBeenCalled();
	});
});
