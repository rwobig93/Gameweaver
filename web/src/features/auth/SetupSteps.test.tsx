import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError } from "@/lib/api/errors";
import { axeViolations } from "@/test/axe";
import { authApi, type SignedIn } from "./api";
import { SETUP_STEPS, type SetupStepDefinition, type SetupStepProps, SetupSteps } from "./SetupSteps";

function FirstStep({ onDone }: SetupStepProps) {
	return (
		<button type="button" onClick={onDone}>
			First done
		</button>
	);
}

function SecondStep({ onDone }: SetupStepProps) {
	return (
		<button type="button" onClick={onDone}>
			Second done
		</button>
	);
}

const FIRST: SetupStepDefinition = { id: "first", label: "First", Component: FirstStep };
const SECOND: SetupStepDefinition = { id: "second", label: "Second", Component: SecondStep };
const PASSWORD = `${crypto.randomUUID()}-pw`;

function renderSteps(onFinished: () => void, steps?: readonly SetupStepDefinition[]) {
	const client = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
	return render(
		<QueryClientProvider client={client}>
			<SetupSteps onFinished={onFinished} {...(steps ? { steps } : {})} />
		</QueryClientProvider>,
	);
}

async function fill(): Promise<void> {
	await userEvent.type(screen.getByLabelText("Setup token"), "token-value");
	await userEvent.type(screen.getByLabelText("Admin username"), "admin");
	await userEvent.type(screen.getByLabelText("Email"), "admin@example.test");
	await userEvent.type(screen.getByLabelText("Password"), PASSWORD);
}

describe("SetupSteps", () => {
	afterEach(() => vi.restoreAllMocks());

	it("keeps the submit button disabled until the password is long enough", async () => {
		const { container } = renderSteps(vi.fn());
		await userEvent.type(screen.getByLabelText("Password"), "short");
		expect(screen.getByRole("button", { name: "Create admin account" })).toBeDisabled();
		expect(screen.getByText(/Too short/)).toBeInTheDocument();
		expect(await axeViolations(container)).toEqual([]);
	});

	it("creates the admin and finishes after the account step", async () => {
		const setup = vi.spyOn(authApi, "completeSetup").mockResolvedValue({} as SignedIn);
		const finished = vi.fn();
		renderSteps(finished, SETUP_STEPS.slice(0, 1));
		await fill();
		await userEvent.click(screen.getByRole("button", { name: "Create admin account" }));
		expect(setup).toHaveBeenCalledWith({ token: "token-value", username: "admin", email: "admin@example.test", password: PASSWORD });
		expect(finished).toHaveBeenCalledTimes(1);
	});

	it("shows the server message when the token is refused", async () => {
		vi.spyOn(authApi, "completeSetup").mockRejectedValue(new ApiError(403, "forbidden", "invalid setup token", "r1"));
		const finished = vi.fn();
		renderSteps(finished);
		await fill();
		await userEvent.click(screen.getByRole("button", { name: "Create admin account" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("invalid setup token");
		expect(finished).not.toHaveBeenCalled();
	});

	it("lists the email step after the admin account", () => {
		expect(SETUP_STEPS.map((step) => step.id)).toEqual(["account", "smtp"]);
	});

	it("walks through every step before it finishes", async () => {
		const finished = vi.fn();
		renderSteps(finished, [FIRST, SECOND]);
		expect(screen.getByRole("list", { name: "Setup steps" })).toBeInTheDocument();
		await userEvent.click(screen.getByRole("button", { name: "First done" }));
		expect(finished).not.toHaveBeenCalled();
		await userEvent.click(screen.getByRole("button", { name: "Second done" }));
		expect(finished).toHaveBeenCalledTimes(1);
	});
});
