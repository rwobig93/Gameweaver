import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { smtpApi } from "@/features/email/api";
import { sessionClient } from "@/features/shell";
import { ApiError } from "@/lib/api/errors";
import { fakeSession } from "@/test/session";
import { SetupSmtpStep } from "./SetupSmtpStep";

const SETTINGS = {
	values: {
		host: "",
		port: "587",
		tls_mode: "starttls" as const,
		username: "",
		from_address: "",
		from_name: "Gameweaver",
		ca_certificate: "",
		trust_all_certificates: false,
	},
	passwordSet: false,
	locked: new Set<string>(),
};

function renderStep(onDone = vi.fn()) {
	const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	render(
		<QueryClientProvider client={client}>
			<SetupSmtpStep onDone={onDone} />
		</QueryClientProvider>,
	);
	return onDone;
}

describe("SetupSmtpStep", () => {
	beforeEach(() => {
		vi.spyOn(sessionClient, "load").mockResolvedValue(fakeSession());
		vi.spyOn(smtpApi, "load").mockResolvedValue(SETTINGS);
	});
	afterEach(() => vi.restoreAllMocks());

	it("defaults the test recipient to the admin's address and keeps Finish locked", async () => {
		renderStep();
		expect(await screen.findByLabelText("Send test email to")).toHaveValue("ada@example.test");
		expect(screen.getByRole("button", { name: "Finish" })).toBeDisabled();
	});

	it("shows each stage of the check, including an authentication failure", async () => {
		vi.spyOn(smtpApi, "validate").mockResolvedValue({
			ok: false,
			certificate_verification_off: false,
			status: "configured",
			stages: [
				{ stage: "config", outcome: "ok", message: "settings are valid" },
				{ stage: "dns", outcome: "ok", message: "name resolved" },
				{ stage: "connect", outcome: "ok", message: "connected" },
				{ stage: "tls", outcome: "ok", message: "encrypted" },
				{ stage: "auth", outcome: "failed", message: "the server refused the user name or password" },
			],
		});
		renderStep();
		await userEvent.type(await screen.findByLabelText("SMTP server"), "smtp.example.test");
		await userEvent.click(screen.getByRole("button", { name: "Validate" }));
		const list = await screen.findByRole("list", { name: "Connection check" });
		expect(list.querySelectorAll("li")).toHaveLength(5);
		expect(list).toHaveTextContent("Sign-in: failed. the server refused the user name or password");
	});

	it("saves what changed, sends the test and unlocks Finish only after it was accepted", async () => {
		const save = vi.spyOn(smtpApi, "save").mockResolvedValue();
		const sendTest = vi.spyOn(smtpApi, "sendTest").mockResolvedValue({ ok: true, message: "ok", server_response: "250 queued", status: "verified" });
		const onDone = renderStep();
		await userEvent.type(await screen.findByLabelText("SMTP server"), "smtp.example.test");
		await userEvent.type(screen.getByLabelText("From address"), "gw@example.test");
		await userEvent.click(screen.getByRole("button", { name: "Send test email" }));
		expect(await screen.findByRole("status")).toHaveTextContent("accepted");
		expect(save).toHaveBeenCalledWith({ host: "smtp.example.test", from_address: "gw@example.test" });
		expect(sendTest).toHaveBeenCalledWith("ada@example.test");
		const finish = screen.getByRole("button", { name: "Finish" });
		expect(finish).toBeEnabled();
		await userEvent.click(finish);
		expect(onDone).toHaveBeenCalledTimes(1);
	});

	it("locks Finish again when a value changes after a successful test", async () => {
		vi.spyOn(smtpApi, "save").mockResolvedValue();
		vi.spyOn(smtpApi, "sendTest").mockResolvedValue({ ok: true, message: "ok", server_response: null, status: "verified" });
		renderStep();
		await userEvent.type(await screen.findByLabelText("SMTP server"), "smtp.example.test");
		await userEvent.type(screen.getByLabelText("From address"), "gw@example.test");
		await userEvent.click(screen.getByRole("button", { name: "Send test email" }));
		await screen.findByRole("status");
		await userEvent.type(screen.getByLabelText("SMTP server"), "x");
		expect(screen.getByRole("button", { name: "Finish" })).toBeDisabled();
	});

	it("shows why a test message was refused and keeps Finish locked", async () => {
		vi.spyOn(smtpApi, "save").mockResolvedValue();
		vi.spyOn(smtpApi, "sendTest").mockResolvedValue({ ok: false, message: "the server refused the sender", server_response: null, status: "configured" });
		renderStep();
		await userEvent.type(await screen.findByLabelText("SMTP server"), "smtp.example.test");
		await userEvent.type(screen.getByLabelText("From address"), "gw@example.test");
		await userEvent.click(screen.getByRole("button", { name: "Send test email" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("the server refused the sender");
		expect(screen.getByRole("button", { name: "Finish" })).toBeDisabled();
	});

	it("shows a refused save", async () => {
		vi.spyOn(smtpApi, "save").mockRejectedValue(new ApiError(400, "validation", "smtp.host must be a host name or address", "r1"));
		renderStep();
		await userEvent.type(await screen.findByLabelText("SMTP server"), "bad host");
		await userEvent.type(screen.getByLabelText("From address"), "gw@example.test");
		await userEvent.click(screen.getByRole("button", { name: "Send test email" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("smtp.host must be a host name or address");
	});

	it("lets the admin postpone the step", async () => {
		const onDone = renderStep();
		await userEvent.click(await screen.findByRole("button", { name: "Do this later" }));
		expect(onDone).toHaveBeenCalledTimes(1);
	});

	it("words the unverified-certificate switch as trusting all certificates", async () => {
		renderStep();
		expect(await screen.findByRole("switch", { name: "Trust all certificates (no verification)" })).toBeInTheDocument();
	});
});
