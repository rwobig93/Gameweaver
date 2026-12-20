import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { smtpApi } from "./api";
import { SmtpSettingsForm } from "./SmtpSettingsForm";

const SETTINGS = {
	values: {
		host: "mail.example.test",
		port: "587",
		tls_mode: "starttls" as const,
		username: "",
		from_address: "gw@example.test",
		from_name: "Gameweaver",
		ca_certificate: "",
		trust_all_certificates: false,
	},
	passwordSet: false,
	locked: new Set<string>(),
};

function renderForm() {
	const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	render(
		<QueryClientProvider client={client}>
			<SmtpSettingsForm defaultRecipient="ada@example.test" />
		</QueryClientProvider>,
	);
}

describe("SmtpSettingsForm", () => {
	beforeEach(() => {
		vi.spyOn(smtpApi, "load").mockResolvedValue(SETTINGS);
	});
	afterEach(() => vi.restoreAllMocks());

	it("saves edits with the Save button without sending a test message", async () => {
		const save = vi.spyOn(smtpApi, "save").mockResolvedValue(undefined);
		const sendTest = vi.spyOn(smtpApi, "sendTest");
		renderForm();
		const saveButton = await screen.findByRole("button", { name: "Save" });
		expect(saveButton).toBeDisabled();
		const host = screen.getByLabelText("SMTP server");
		await userEvent.clear(host);
		await userEvent.type(host, "relay.example.test");
		expect(saveButton).toBeEnabled();
		await userEvent.click(saveButton);
		await waitFor(() => expect(save).toHaveBeenCalledWith({ host: "relay.example.test" }));
		expect(sendTest).not.toHaveBeenCalled();
		expect(await screen.findByText("Saved.")).toBeInTheDocument();
		expect(saveButton).toBeDisabled();
	});

	it("shows why a save failed", async () => {
		vi.spyOn(smtpApi, "save").mockRejectedValue(new Error("down"));
		renderForm();
		await userEvent.type(await screen.findByLabelText("Username"), "mailer");
		await userEvent.click(screen.getByRole("button", { name: "Save" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("Could not reach the server");
	});
});
